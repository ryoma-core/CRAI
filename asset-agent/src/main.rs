mod windows_job;
use reqwest::{Client, Url};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeSet, HashMap},
    env, fs,
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};
use tokio::{
    io::AsyncReadExt,
    process::Command as AsyncCommand,
    time::{sleep, timeout},
};
use uuid::Uuid;

async fn spawn_sandboxed_async(
    mut command: AsyncCommand,
    context: &str,
) -> Result<(tokio::process::Child, Option<windows_job::JobGuard>), String> {
    if !windows_job::quota_requested() {
        return Err(format!(
            "{context}: this operating system has no enforced Asset Agent process quota backend"
        ));
    }
    windows_job::prepare_async(&mut command)
        .map_err(|error| format!("{context}: sandbox configuration failed: {error}"))?;
    let mut child = command
        .spawn()
        .map_err(|error| format!("{context}: {error}"))?;
    let Some(process_id) = child.id() else {
        let _ = child.start_kill();
        let _ = child.wait().await;
        return Err(format!("{context}: child process ID is unavailable"));
    };
    match windows_job::attach(process_id) {
        Ok(guard) => Ok((child, guard)),
        Err(error) => {
            let _ = child.start_kill();
            let _ = child.wait().await;
            Err(format!(
                "{context}: could not enforce Asset Agent process limits: {error}"
            ))
        }
    }
}

fn spawn_sandboxed_std(
    mut command: Command,
    context: &str,
) -> Result<(std::process::Child, Option<windows_job::JobGuard>), String> {
    if !windows_job::quota_requested() {
        return Err(format!(
            "{context}: this operating system has no enforced Asset Agent process quota backend"
        ));
    }
    windows_job::prepare_std(&mut command)
        .map_err(|error| format!("{context}: sandbox configuration failed: {error}"))?;
    let mut child = command
        .spawn()
        .map_err(|error| format!("{context}: {error}"))?;
    match windows_job::attach(child.id()) {
        Ok(guard) => Ok((child, guard)),
        Err(error) => {
            let _ = child.kill();
            let _ = child.wait();
            Err(format!(
                "{context}: could not enforce Asset Agent process limits: {error}"
            ))
        }
    }
}

const AGENT_VERSION: &str = env!("CARGO_PKG_VERSION");
const CONFIG_FILE: &str = "asset-agent.json";
const CONFIG_DPAPI_MAGIC: &[u8] = b"CRAI-DPAPI-V1\0";

const APPCONTAINER_SUPERVISOR_SCRIPT: &str =
    include_str!("../scripts/Invoke-CraiAppContainerWorker.ps1");

#[cfg(windows)]
fn powershell_executable() -> Result<PathBuf, String> {
    let windows = env::var_os("WINDIR").ok_or("WINDIR is not set")?;
    let executable = PathBuf::from(windows)
        .join("System32")
        .join("WindowsPowerShell")
        .join("v1.0")
        .join("powershell.exe");
    if !executable.is_file() {
        return Err(format!(
            "Windows PowerShell was not found: {}",
            executable.display()
        ));
    }
    Ok(executable)
}

#[cfg(windows)]
fn appcontainer_supervisor_script_path() -> Result<PathBuf, String> {
    let directory = dirs::data_local_dir()
        .ok_or("Could not resolve LOCALAPPDATA for AppContainer supervisor")?
        .join("CRAI")
        .join("AssetAgent")
        .join("Supervisor");
    fs::create_dir_all(&directory)
        .map_err(|error| format!("Create AppContainer supervisor directory: {error}"))?;
    let destination = directory.join("Invoke-CraiAppContainerWorker.ps1");
    if fs::read(&destination).ok().as_deref() == Some(APPCONTAINER_SUPERVISOR_SCRIPT.as_bytes()) {
        restrict_config_file_acl(&destination)?;
        return Ok(destination);
    }
    let temporary = destination.with_extension("ps1.tmp");
    fs::write(&temporary, APPCONTAINER_SUPERVISOR_SCRIPT)
        .map_err(|error| format!("Write AppContainer supervisor script: {error}"))?;
    if let Err(error) = restrict_config_file_acl(&temporary) {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    if let Err(error) = publish_config_file(&temporary, &destination) {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    restrict_config_file_acl(&destination)?;
    Ok(destination)
}

#[cfg(windows)]
fn recover_appcontainer_acl_journal() -> Result<(), String> {
    let journal_directory = dirs::data_local_dir()
        .ok_or("Could not resolve LOCALAPPDATA for AppContainer ACL recovery")?
        .join("CRAI")
        .join("AssetAgent")
        .join("AclRecovery");
    let entries = match fs::read_dir(&journal_directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(format!(
                "Inspect AppContainer ACL recovery directory: {error}"
            ))
        }
    };
    let has_pending_journal = entries.filter_map(Result::ok).any(|entry| {
        entry
            .path()
            .extension()
            .is_some_and(|extension| extension.to_string_lossy().eq_ignore_ascii_case("json"))
    });
    if !has_pending_journal {
        return Ok(());
    }
    let script = appcontainer_supervisor_script_path()?;
    let executable = powershell_executable()?;
    let output = Command::new(executable)
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
        ])
        .arg(&script)
        .arg("-RecoverOnly")
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("Start AppContainer ACL recovery: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "AppContainer ACL recovery failed ({}): {}{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(())
}

#[cfg(not(windows))]
fn recover_appcontainer_acl_journal() -> Result<(), String> {
    Ok(())
}

async fn spawn_sandboxed_supervisor_async(
    mut command: AsyncCommand,
    context: &str,
) -> Result<(tokio::process::Child, Option<windows_job::JobGuard>), String> {
    if !windows_job::quota_requested() {
        return Err(format!(
            "{context}: Windows Job Object containment is unavailable"
        ));
    }
    windows_job::prepare_supervisor_async(&mut command)
        .map_err(|error| format!("{context}: supervisor configuration failed: {error}"))?;
    let mut child = command
        .spawn()
        .map_err(|error| format!("{context}: {error}"))?;
    let Some(process_id) = child.id() else {
        let _ = child.start_kill();
        let _ = child.wait().await;
        return Err(format!("{context}: supervisor process ID is unavailable"));
    };
    match windows_job::attach(process_id) {
        Ok(guard) => Ok((child, guard)),
        Err(error) => {
            let _ = child.start_kill();
            let _ = child.wait().await;
            Err(format!(
                "{context}: could not contain AppContainer supervisor: {error}"
            ))
        }
    }
}

#[cfg(windows)]
mod windows_dpapi {
    use std::{ffi::c_void, io, ptr, slice};

    const CRYPTPROTECT_UI_FORBIDDEN: u32 = 0x1;

    #[repr(C)]
    struct DataBlob {
        cb_data: u32,
        pb_data: *mut u8,
    }

    #[link(name = "Crypt32")]
    unsafe extern "system" {
        fn CryptProtectData(
            data_in: *const DataBlob,
            description: *const u16,
            optional_entropy: *const DataBlob,
            reserved: *mut c_void,
            prompt: *mut c_void,
            flags: u32,
            data_out: *mut DataBlob,
        ) -> i32;
        fn CryptUnprotectData(
            data_in: *const DataBlob,
            description: *mut *mut u16,
            optional_entropy: *const DataBlob,
            reserved: *mut c_void,
            prompt: *mut c_void,
            flags: u32,
            data_out: *mut DataBlob,
        ) -> i32;
    }

    #[link(name = "Kernel32")]
    unsafe extern "system" {
        fn LocalFree(memory: *mut c_void) -> *mut c_void;
    }

    fn input_blob(data: &[u8]) -> Result<DataBlob, String> {
        let cb_data = u32::try_from(data.len())
            .map_err(|_| "Credential payload exceeds the Windows DPAPI size limit".to_string())?;
        Ok(DataBlob {
            cb_data,
            pb_data: data.as_ptr() as *mut u8,
        })
    }

    unsafe fn copy_and_free(blob: &mut DataBlob) -> Result<Vec<u8>, String> {
        if blob.cb_data > 0 && blob.pb_data.is_null() {
            return Err("Windows DPAPI returned an invalid output buffer".into());
        }
        let output = if blob.cb_data == 0 {
            Vec::new()
        } else {
            unsafe { slice::from_raw_parts(blob.pb_data, blob.cb_data as usize) }.to_vec()
        };
        if !blob.pb_data.is_null() {
            let _ = unsafe { LocalFree(blob.pb_data.cast()) };
            blob.pb_data = ptr::null_mut();
        }
        Ok(output)
    }

    pub fn protect(plaintext: &[u8]) -> Result<Vec<u8>, String> {
        let input = input_blob(plaintext)?;
        let mut output = DataBlob {
            cb_data: 0,
            pb_data: ptr::null_mut(),
        };
        let success = unsafe {
            CryptProtectData(
                &input,
                ptr::null(),
                ptr::null(),
                ptr::null_mut(),
                ptr::null_mut(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        };
        if success == 0 {
            return Err(format!(
                "CryptProtectData failed: {}",
                io::Error::last_os_error()
            ));
        }
        unsafe { copy_and_free(&mut output) }
    }

    pub fn unprotect(ciphertext: &[u8]) -> Result<Vec<u8>, String> {
        let input = input_blob(ciphertext)?;
        let mut output = DataBlob {
            cb_data: 0,
            pb_data: ptr::null_mut(),
        };
        let mut description: *mut u16 = ptr::null_mut();
        let success = unsafe {
            CryptUnprotectData(
                &input,
                &mut description,
                ptr::null(),
                ptr::null_mut(),
                ptr::null_mut(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        };
        if !description.is_null() {
            unsafe {
                let _ = LocalFree(description.cast());
            }
        }
        if success == 0 {
            return Err(format!(
                "CryptUnprotectData failed for the current Windows user: {}",
                io::Error::last_os_error()
            ));
        }
        unsafe { copy_and_free(&mut output) }
    }
}

fn protect_config_payload(plaintext: &[u8]) -> Result<Vec<u8>, String> {
    #[cfg(windows)]
    {
        windows_dpapi::protect(plaintext)
    }
    #[cfg(not(windows))]
    {
        let _ = plaintext;
        Err("Asset Agent credentials can only be persisted with Windows DPAPI on Windows".into())
    }
}

fn unprotect_config_payload(ciphertext: &[u8]) -> Result<Vec<u8>, String> {
    #[cfg(windows)]
    {
        windows_dpapi::unprotect(ciphertext)
    }
    #[cfg(not(windows))]
    {
        let _ = ciphertext;
        Err("DPAPI-protected Asset Agent credentials can only be opened on Windows".into())
    }
}
const GRAPHICS_ENGINEERING_POLICY: &str =
    include_str!("../../docs/engineering/GRAPHICS_PERFORMANCE_POLICY.md");

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Config {
    backend_url: String,
    device_id: String,
    asset_project_id: String,
    token: String,
    blender_exe: Option<String>,
    directories: HashMap<String, String>,
}
#[derive(Deserialize)]
struct CommandEnvelope {
    command: Option<AgentCommand>,
}
#[derive(Deserialize)]
struct AgentCommand {
    id: String,
    claim_epoch: i64,
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    payload: Value,
}
#[derive(Deserialize)]
struct JobEnvelope {
    job: Option<AgentJob>,
}
#[derive(Clone, Deserialize)]
struct AgentJob {
    id: String,
    title: String,
    brief: String,
    job_type: String,
    parameters: Value,
}

fn config_path() -> Result<PathBuf, String> {
    let base = dirs::data_local_dir()
        .ok_or("Could not resolve LOCALAPPDATA")?
        .join("CRAI");
    fs::create_dir_all(&base).map_err(|e| format!("Create config directory: {e}"))?;
    Ok(base.join(CONFIG_FILE))
}
fn load_config() -> Result<Config, String> {
    let path = config_path()?;
    let stored = fs::read(&path).map_err(|e| format!("Read {}: {e}", path.display()))?;
    let is_protected = stored.starts_with(CONFIG_DPAPI_MAGIC);
    let plaintext = if is_protected {
        unprotect_config_payload(&stored[CONFIG_DPAPI_MAGIC.len()..])?
    } else {
        stored
    };
    let config: Config =
        serde_json::from_slice(&plaintext).map_err(|e| format!("Parse agent config: {e}"))?;

    // Migrate legacy plaintext credentials once, after successfully parsing them.
    // The new file is encrypted for the current Windows user and ACL-restricted.
    #[cfg(windows)]
    if !is_protected {
        save_config(&config)?;
        println!("Migrated legacy Asset Agent credentials to Windows DPAPI protection.");
    }

    Ok(config)
}
#[cfg(windows)]
fn restrict_config_file_acl(path: &Path) -> Result<(), String> {
    let identity = Command::new("whoami.exe")
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|error| format!("Resolve current Windows identity: {error}"))?;
    if !identity.status.success() {
        return Err(format!(
            "Resolve current Windows identity failed: {}",
            String::from_utf8_lossy(&identity.stderr).trim()
        ));
    }
    let identity = String::from_utf8(identity.stdout)
        .map_err(|error| format!("Windows identity is not valid UTF-8: {error}"))?;
    let identity = identity.trim();
    if identity.is_empty() {
        return Err(
            "Current Windows identity is empty; refusing to write an unprotected credential file"
                .into(),
        );
    }
    let grant = format!("{identity}:(F)");
    let result = Command::new("icacls.exe")
        .arg(path)
        .arg("/inheritance:r")
        .arg("/grant:r")
        .arg(grant)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("Start icacls.exe for credential protection: {error}"))?;
    if !result.status.success() {
        return Err(format!(
            "Could not restrict credential file ACL: {}",
            String::from_utf8_lossy(&result.stderr).trim()
        ));
    }
    Ok(())
}

#[cfg(not(windows))]
fn restrict_config_file_acl(_path: &Path) -> Result<(), String> {
    Ok(())
}

#[cfg(windows)]
fn publish_config_file(temporary: &Path, destination: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;

    const MOVEFILE_REPLACE_EXISTING: u32 = 0x1;
    const MOVEFILE_WRITE_THROUGH: u32 = 0x8;

    #[link(name = "Kernel32")]
    unsafe extern "system" {
        fn MoveFileExW(existing_name: *const u16, new_name: *const u16, flags: u32) -> i32;
    }

    let existing: Vec<u16> = temporary.as_os_str().encode_wide().chain(Some(0)).collect();
    let new_name: Vec<u16> = destination
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect();
    let moved = unsafe {
        MoveFileExW(
            existing.as_ptr(),
            new_name.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if moved == 0 {
        return Err(format!(
            "Atomically replace protected agent configuration: {}",
            io::Error::last_os_error()
        ));
    }
    Ok(())
}

#[cfg(not(windows))]
fn publish_config_file(temporary: &Path, destination: &Path) -> Result<(), String> {
    fs::rename(temporary, destination)
        .map_err(|error| format!("Publish agent configuration: {error}"))
}

fn save_config(config: &Config) -> Result<(), String> {
    let path = config_path()?;
    let tmp = path.with_extension("tmp");
    let plaintext = serde_json::to_vec_pretty(config).map_err(|e| e.to_string())?;
    let ciphertext = protect_config_payload(&plaintext)?;
    let mut stored = Vec::with_capacity(CONFIG_DPAPI_MAGIC.len() + ciphertext.len());
    stored.extend_from_slice(CONFIG_DPAPI_MAGIC);
    stored.extend_from_slice(&ciphertext);
    fs::write(&tmp, stored).map_err(|e| e.to_string())?;
    if let Err(error) = restrict_config_file_acl(&tmp) {
        let _ = fs::remove_file(&tmp);
        return Err(error);
    }
    if let Err(error) = publish_config_file(&tmp, &path) {
        let _ = fs::remove_file(&tmp);
        return Err(error);
    }
    println!(
        "Agent configuration saved with current-user DPAPI encryption and a restricted ACL: {}",
        path.display()
    );
    Ok(())
}
fn normalize_backend_url(input: &str) -> Result<String, String> {
    let mut url = Url::parse(input.trim()).map_err(|e| format!("Invalid backend URL: {e}"))?;
    if url.scheme() != "https"
        && !(url.scheme() == "http"
            && (url.host_str() == Some("127.0.0.1") || url.host_str() == Some("localhost")))
    {
        return Err(
            "Backend URL must use HTTPS (HTTP is allowed only for localhost testing)".into(),
        );
    }
    url.set_path("");
    url.set_query(None);
    url.set_fragment(None);
    Ok(url.to_string().trim_end_matches('/').to_string())
}
async fn pair(url: &str) -> Result<(), String> {
    let backend = normalize_backend_url(url)?;
    print!("16-character pairing code: ");
    io::stdout().flush().map_err(|e| e.to_string())?;
    let mut code = String::new();
    io::stdin()
        .read_line(&mut code)
        .map_err(|e| e.to_string())?;
    let client = Client::builder()
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|e| e.to_string())?;
    let name = env::var("COMPUTERNAME").unwrap_or_else(|_| "Windows Asset Workstation".into());
    let response=client.post(format!("{backend}/api/asset-agent/enroll"))
        .json(&json!({"pairing_code":code.trim(),"name":name,"os":env::consts::OS,"blender_path":find_blender().map(|p|p.to_string_lossy().to_string()),"blender_version":blender_version()}))
        .send().await.map_err(|e|format!("Enrollment request failed: {e}"))?;
    let status = response.status();
    let body: Value = response.json().await.map_err(|e| e.to_string())?;
    if !status.is_success() {
        return Err(body["error"]
            .as_str()
            .unwrap_or("Enrollment rejected")
            .to_string());
    }
    let config = Config {
        backend_url: backend,
        device_id: body["device_id"]
            .as_str()
            .ok_or("Missing device_id")?
            .to_string(),
        asset_project_id: body["asset_project_id"]
            .as_str()
            .ok_or("Missing asset_project_id")?
            .to_string(),
        token: body["token"].as_str().ok_or("Missing token")?.to_string(),
        blender_exe: find_blender().map(|p| p.to_string_lossy().to_string()),
        directories: HashMap::new(),
    };
    save_config(&config)?;
    println!(
        "Paired with Asset Project {}. Device ID: {}",
        config.asset_project_id, config.device_id
    );
    Ok(())
}
fn find_blender() -> Option<PathBuf> {
    if let Ok(value) = env::var("BLENDER_EXE") {
        let p = PathBuf::from(value);
        if p.is_file() {
            return Some(p);
        }
    }
    if let Some(path) = env::var_os("PATH") {
        for directory in env::split_paths(&path) {
            for executable in ["blender.exe", "blender"] {
                let candidate = directory.join(executable);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    for root in [r"C:\Program Files\Blender Foundation", r"C:\Program Files"] {
        let path = Path::new(root);
        if let Ok(entries) = fs::read_dir(path) {
            for entry in entries.flatten() {
                let candidate = entry.path().join("blender.exe");
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}
fn blender_version() -> Option<String> {
    let exe = find_blender()?;
    let probe_dir = env::temp_dir().join(format!("crai-blender-version-{}", Uuid::new_v4()));
    fs::create_dir_all(&probe_dir).ok()?;

    let mut command = Command::new(exe);
    command
        .args(["--background", "--version"])
        .current_dir(&probe_dir)
        .env("HOME", &probe_dir)
        .env_remove("BLENDER_USER_CONFIG")
        .env_remove("BLENDER_USER_SCRIPTS")
        .env_remove("BLENDER_USER_DATAFILES")
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("XDG_DATA_HOME")
        .env_remove("PYTHONPATH")
        .env_remove("VIRTUAL_ENV")
        .env_remove("CONDA_PREFIX")
        .env_remove("CARGO_HOME")
        .env_remove("RUSTUP_HOME")
        .env_remove("CARGO_TARGET_DIR")
        .env_remove("CARGO_BUILD_TARGET")
        .env_remove("RUSTFLAGS")
        .env_remove("CARGO_ENCODED_RUSTFLAGS")
        .env_remove("CARGO_TERM_COLOR")
        .env_remove("CI")
        .env_remove("PYTHONDONTWRITEBYTECODE")
        .env_remove("RUST_LOG")
        .env_remove("RUST_BACKTRACE")
        .env_remove("NODE_ENV")
        .env_remove("BLENDER_EXE")
        .env_remove("CRAI_ASSET_MANIFEST")
        .env_remove("CRAI_ASSET_SANDBOX_READ_PATHS")
        .env_remove("CRAI_ASSET_SANDBOX_WRITE_PATHS")
        .env_remove("CRAI_ASSET_SANDBOX_DEVICE_PATHS")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    let version = (|| {
        let (child, guard) = spawn_sandboxed_std(command, "Blender version probe").ok()?;
        let output = child.wait_with_output().ok()?;
        drop(guard);
        if !output.status.success() {
            return None;
        }
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .next()
            .map(str::to_string)
    })();

    let _ = fs::remove_dir_all(probe_dir);
    version
}
fn api(client: &Client, config: &Config, path: &str) -> reqwest::RequestBuilder {
    client
        .get(format!("{}{path}", config.backend_url))
        .header("x-crai-agent-token", &config.token)
}

fn api_post(client: &Client, config: &Config, path: &str) -> reqwest::RequestBuilder {
    client
        .post(format!("{}{path}", config.backend_url))
        .header("x-crai-agent-token", &config.token)
}

fn is_authentication_failure(status: reqwest::StatusCode) -> bool {
    matches!(
        status,
        reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN
    )
}

const ACTIVE_JOB_HEARTBEAT_FAILURE_LIMIT: u32 = 3;

fn active_job_heartbeat_failure_requires_termination(
    status: Option<reqwest::StatusCode>,
    consecutive_failures: u32,
) -> bool {
    status.is_some_and(is_authentication_failure)
        || consecutive_failures >= ACTIVE_JOB_HEARTBEAT_FAILURE_LIMIT
}
async fn post_json(
    client: &Client,
    config: &Config,
    path: &str,
    payload: Value,
) -> Result<Value, String> {
    let response = api_post(client, config, path)
        .json(&payload)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = response.status();
    let body = response.json::<Value>().await.map_err(|e| e.to_string())?;
    if !status.is_success() {
        return Err(body["error"]
            .as_str()
            .unwrap_or("Backend rejected request")
            .to_string());
    }
    Ok(body)
}
#[cfg(windows)]
fn choose_directory(title: &str) -> Result<PathBuf, String> {
    let selected = rfd::FileDialog::new()
        .set_title(title)
        .pick_folder()
        .ok_or("Directory selection cancelled")?;
    let canonical = fs::canonicalize(&selected).map_err(|e| e.to_string())?;
    if !canonical.is_dir() {
        return Err("Selected path is not a directory".into());
    }
    Ok(canonical)
}

#[cfg(not(windows))]
fn choose_directory(_title: &str) -> Result<PathBuf, String> {
    Err("Interactive directory selection is supported only by the Windows Asset Agent".into())
}
async fn promote_asset_command(
    client: &Client,
    config: &Config,
    command: &AgentCommand,
) -> Result<(), String> {
    let promotion_id = command
        .payload
        .get("promotion_id")
        .and_then(Value::as_str)
        .ok_or("Promotion ID is missing")?;
    let game_project_id = command
        .payload
        .get("game_project_id")
        .and_then(Value::as_str)
        .ok_or("Game Project ID is missing")?;
    let artifact_url = command
        .payload
        .get("artifact_url")
        .and_then(Value::as_str)
        .ok_or("Artifact URL is missing")?;
    let expected_sha = command
        .payload
        .get("sha256")
        .and_then(Value::as_str)
        .ok_or("Artifact SHA-256 is missing")?;
    let relative_raw = command
        .payload
        .get("destination_relative_path")
        .and_then(Value::as_str)
        .ok_or("Promotion destination is missing")?;
    if !artifact_url.starts_with("/api/asset-projects/")
        || !artifact_url.ends_with("/artifacts/asset.glb")
    {
        return Err(
            "Promotion artifact URL is outside the supported Asset artifact endpoint".into(),
        );
    }
    let relative = PathBuf::from(relative_raw);
    if relative.is_absolute()
        || relative
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
        || !relative_raw.starts_with("Assets/CRAI/")
        || !relative_raw.to_ascii_lowercase().ends_with(".glb")
    {
        return Err("Promotion destination must be a safe Assets/CRAI relative GLB path".into());
    }
    let directory_key = format!("game_project:{game_project_id}");
    let registered = config
        .directories
        .get(&directory_key)
        .ok_or("No local directory registered for this linked Game Project")?;
    let root = PathBuf::from(registered)
        .canonicalize()
        .map_err(|error| format!("Resolve Game Project root: {error}"))?;
    if !root.is_dir() {
        return Err("Registered Game Project root is not a directory".into());
    }
    let response = api(client, config, artifact_url)
        .send()
        .await
        .map_err(|error| format!("Download approved GLB: {error}"))?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("GLB download rejected: HTTP {status}"));
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|error| format!("Read GLB download: {error}"))?;
    let _ = validate_glb_bytes(&bytes)?;
    let actual_sha = hex::encode(Sha256::digest(&bytes));
    if !actual_sha.eq_ignore_ascii_case(expected_sha) {
        return Err(format!(
            "GLB SHA-256 mismatch: expected {expected_sha}, got {actual_sha}"
        ));
    }
    let destination = root.join(&relative);
    let parent = destination
        .parent()
        .ok_or("Promotion destination has no parent directory")?;
    fs::create_dir_all(parent).map_err(|error| format!("Create promotion directory: {error}"))?;
    let canonical_parent = fs::canonicalize(parent)
        .map_err(|error| format!("Resolve promotion directory: {error}"))?;
    if !canonical_parent.starts_with(&root) {
        return Err("Promotion destination escaped the registered Game Project root".into());
    }
    if destination.exists() {
        let existing = fs::read(&destination)
            .map_err(|error| format!("Read existing promotion target: {error}"))?;
        let _ = validate_glb_bytes(&existing)?;
        let existing_sha = hex::encode(Sha256::digest(&existing));
        if existing_sha.eq_ignore_ascii_case(expected_sha) {
            println!(
                "Promotion already exists with the expected SHA-256: {}",
                destination.display()
            );
            return Ok(());
        }
        return Err(format!(
            "Promotion refused to overwrite a different existing file: {}",
            destination.display()
        ));
    }
    let temporary = canonical_parent.join(format!(".asset-promotion-{promotion_id}.uploading"));
    {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .map_err(|error| format!("Create promotion staging file: {error}"))?;
        file.write_all(&bytes)
            .map_err(|error| format!("Write promotion staging file: {error}"))?;
        file.sync_all()
            .map_err(|error| format!("Flush promotion staging file: {error}"))?;
    }
    let publish = fs::hard_link(&temporary, &destination);
    let _ = fs::remove_file(&temporary);
    publish
        .map_err(|error| format!("Publish GLB without overwriting an existing asset: {error}"))?;
    println!(
        "Promoted GLB to {} (sha256 {})",
        destination.display(),
        actual_sha
    );
    Ok(())
}
async fn handle_command(
    client: &Client,
    config: &mut Config,
    command: AgentCommand,
) -> Result<(), String> {
    match command.kind.as_str() {
        "select_directory" => {
            let selected = choose_directory("Select CRAI Asset Project directory")?;
            let directory_id = Uuid::new_v4().to_string();
            let label = selected
                .file_name()
                .and_then(|value| value.to_str())
                .unwrap_or("Asset Project")
                .to_string();
            config.directories.insert(
                config.asset_project_id.clone(),
                selected.to_string_lossy().to_string(),
            );
            save_config(config)?;
            post_json(
                client,
                config,
                &format!("/api/asset-agent/commands/{}/complete", command.id),
                json!({"claim_epoch":command.claim_epoch,"success":true,"directory_id":directory_id,"display_label":label}),
            )
            .await?;
            println!("Registered local Asset Project directory: {label}");
        }
        "select_game_project_directory" => {
            let game_project_id = command
                .payload
                .get("game_project_id")
                .and_then(Value::as_str)
                .ok_or("Game Project ID missing from directory command")?;
            let selected = choose_directory("Select linked Game Project root directory")?;
            let directory_id = Uuid::new_v4().to_string();
            let label = selected
                .file_name()
                .and_then(|value| value.to_str())
                .unwrap_or("Game Project")
                .to_string();
            config.directories.insert(
                format!("game_project:{game_project_id}"),
                selected.to_string_lossy().to_string(),
            );
            save_config(config)?;
            post_json(client,config,&format!("/api/asset-agent/commands/{}/complete",command.id),
                json!({"claim_epoch":command.claim_epoch,"success":true,"directory_id":directory_id,"display_label":label,"game_project_id":game_project_id})).await?;
            println!("Registered linked Game Project directory: {label}");
        }
        "promote_asset" => match promote_asset_command(client, config, &command).await {
            Ok(()) => {
                if let Err(error) = post_json(
                    client,
                    config,
                    &format!("/api/asset-agent/commands/{}/complete", command.id),
                    json!({"claim_epoch":command.claim_epoch,"success":true,"promotion_id":command.payload["promotion_id"]}),
                )
                .await
                {
                    eprintln!("Promotion was published but completion acknowledgement failed; the idempotent command will retry: {error}");
                }
            }
            Err(error) => return Err(error),
        },
        other => return Err(format!("Unsupported agent command: {other}")),
    }
    Ok(())
}
fn read_tail(path: &Path, max_bytes: u64) -> String {
    let Ok(mut file) = File::open(path) else {
        return String::new();
    };
    let Ok(metadata) = file.metadata() else {
        return String::new();
    };
    let start = metadata.len().saturating_sub(max_bytes);
    if file.seek(SeekFrom::Start(start)).is_err() {
        return String::new();
    }
    let mut bytes = Vec::new();
    let _ = file.take(max_bytes).read_to_end(&mut bytes);
    String::from_utf8_lossy(&bytes).into_owned()
}
fn base64_sextet(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

fn data_uri_payload_length(uri: &str) -> Result<usize, String> {
    let remainder = uri
        .strip_prefix("data:")
        .ok_or("Embedded asset URI must use the data scheme")?;
    let (metadata, payload) = remainder
        .split_once(',')
        .ok_or("Data URI is missing its payload separator")?;
    if metadata
        .split(';')
        .last()
        .is_some_and(|parameter| parameter.eq_ignore_ascii_case("base64"))
    {
        let bytes = payload.as_bytes();
        if bytes.len() % 4 != 0 {
            return Err("Base64 data URI payload has an invalid encoded length".into());
        }
        let padding = if payload.ends_with("==") {
            2
        } else if payload.ends_with('=') {
            1
        } else {
            0
        };
        let data_len = bytes.len().saturating_sub(padding);
        if bytes[..data_len]
            .iter()
            .any(|byte| !byte.is_ascii_alphanumeric() && !matches!(*byte, b'+' | b'/'))
            || bytes[data_len..].iter().any(|byte| *byte != b'=')
        {
            return Err("Base64 data URI payload contains invalid characters or padding".into());
        }
        if (padding == 1 && data_len % 4 != 3) || (padding == 2 && data_len % 4 != 2) {
            return Err("Base64 data URI payload has invalid padding".into());
        }
        if padding > 0 {
            let last_sextet = data_len
                .checked_sub(1)
                .and_then(|index| bytes.get(index))
                .and_then(|byte| base64_sextet(*byte))
                .ok_or_else(|| "Base64 data URI payload has invalid final quantum".to_string())?;
            // RFC 4648 requires unused low bits in the final sextet to be zero.
            let unused_bits = if padding == 2 { 4 } else { 2 };
            let unused_mask = (1u8 << unused_bits) - 1;
            if last_sextet & unused_mask != 0 {
                return Err("Base64 data URI payload has non-zero unused padding bits".into());
            }
        }
        return (bytes.len() / 4)
            .checked_mul(3)
            .and_then(|length| length.checked_sub(padding))
            .ok_or_else(|| "Base64 data URI decoded length overflow".into());
    }

    let bytes = payload.as_bytes();
    let mut decoded_length = 0usize;
    let mut index = 0usize;
    while index < bytes.len() {
        match bytes[index] {
            b'%' => {
                if index + 2 >= bytes.len()
                    || !bytes[index + 1].is_ascii_hexdigit()
                    || !bytes[index + 2].is_ascii_hexdigit()
                {
                    return Err("Percent-encoded data URI contains an invalid escape".into());
                }
                index += 3;
            }
            byte if byte.is_ascii_graphic() => index += 1,
            _ => return Err("Data URI payload contains an invalid character".into()),
        }
        decoded_length = decoded_length
            .checked_add(1)
            .ok_or_else(|| "Data URI decoded length overflow".to_string())?;
    }
    Ok(decoded_length)
}

fn validate_glb_bytes(bytes: &[u8]) -> Result<Value, String> {
    if bytes.len() < 20 || bytes.len() > 128 * 1024 * 1024 {
        return Err("GLB must be between 20 bytes and 128 MiB".into());
    }
    if bytes.get(0..4) != Some(&b"glTF"[..]) {
        return Err("GLB magic header is invalid".into());
    }
    let version = u32::from_le_bytes(
        bytes[4..8]
            .try_into()
            .map_err(|_| "GLB version header is truncated")?,
    );
    let declared_length = u32::from_le_bytes(
        bytes[8..12]
            .try_into()
            .map_err(|_| "GLB length header is truncated")?,
    ) as usize;
    if version != 2 || declared_length != bytes.len() {
        return Err(format!(
            "GLB header mismatch: version={version}, declared={declared_length}, actual={}",
            bytes.len()
        ));
    }
    const JSON_CHUNK: u32 = 0x4E4F534A;
    const BIN_CHUNK: u32 = 0x004E4942;
    let mut cursor = 12usize;
    let mut json_document: Option<Value> = None;
    let mut json_chunk_bytes = 0usize;
    let mut binary_chunk_bytes = 0usize;
    let mut binary_chunk_data_start = None;
    let mut seen_binary_chunk = false;
    let mut chunk_count = 0usize;
    while cursor < bytes.len() {
        if bytes.len().saturating_sub(cursor) < 8 {
            return Err("GLB contains a truncated chunk header".into());
        }
        let chunk_length =
            u32::from_le_bytes(bytes[cursor..cursor + 4].try_into().unwrap()) as usize;
        let chunk_type = u32::from_le_bytes(bytes[cursor + 4..cursor + 8].try_into().unwrap());
        cursor += 8;
        let end = cursor
            .checked_add(chunk_length)
            .ok_or("GLB chunk length overflow")?;
        if chunk_length % 4 != 0 || end > bytes.len() {
            return Err("GLB chunk length is unaligned or exceeds the container".into());
        }
        if chunk_count == 0 && chunk_type != JSON_CHUNK {
            return Err("GLB JSON chunk must be the first chunk".into());
        }
        if chunk_type == JSON_CHUNK {
            if json_document.is_some() {
                return Err("GLB contains multiple JSON chunks".into());
            }
            json_chunk_bytes = chunk_length;
            json_document = Some(
                serde_json::from_slice(&bytes[cursor..end])
                    .map_err(|error| format!("GLB JSON chunk is invalid: {error}"))?,
            );
        } else if chunk_type == BIN_CHUNK {
            if chunk_count != 1 {
                return Err("GLB BIN chunk must immediately follow the JSON chunk".into());
            }
            if json_document.is_none() || seen_binary_chunk {
                return Err("GLB BIN chunk is duplicated or precedes JSON".into());
            }
            seen_binary_chunk = true;
            binary_chunk_bytes = chunk_length;
            binary_chunk_data_start = Some(cursor);
        }
        cursor = end;
        chunk_count += 1;
    }
    if cursor != bytes.len() || json_document.is_none() {
        return Err("GLB container is missing its complete JSON chunk".into());
    }
    let document = json_document.unwrap();
    let asset_version = document
        .pointer("/asset/version")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if asset_version != "2.0" {
        return Err("GLB JSON asset.version must be 2.0".into());
    }
    let buffers = document
        .get("buffers")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for (index, buffer) in buffers.iter().enumerate() {
        let required = buffer
            .get("byteLength")
            .and_then(Value::as_u64)
            .ok_or_else(|| format!("GLB buffer {index} has no valid byteLength"))?;
        if let Some(uri_value) = buffer.get("uri") {
            let uri = uri_value
                .as_str()
                .ok_or_else(|| format!("GLB buffer {index} has an invalid URI"))?;
            if !uri.starts_with("data:") {
                return Err(format!("GLB buffer {index} references an external URI that is not packaged with the asset"));
            }
            let actual_length = data_uri_payload_length(uri)
                .map_err(|error| format!("GLB buffer {index} data URI is invalid: {error}"))?;
            if actual_length as u64 != required {
                return Err(format!(
                    "GLB buffer {index} data URI decodes to {actual_length} bytes but byteLength declares {required}"
                ));
            }
        } else if index == 0 {
            if !seen_binary_chunk || required > binary_chunk_bytes as u64 {
                return Err("GLB embedded buffer byteLength exceeds or lacks its BIN chunk".into());
            }
            let padding_length = binary_chunk_bytes as u64 - required;
            if padding_length > 3 {
                return Err("GLB BIN chunk contains more than three padding bytes".into());
            }
            let required_length = usize::try_from(required)
                .map_err(|_| "GLB embedded buffer length is out of range")?;
            let padding_start = binary_chunk_data_start
                .and_then(|start| start.checked_add(required_length))
                .ok_or("GLB BIN chunk padding offset overflow")?;
            let padding_end = binary_chunk_data_start
                .and_then(|start| start.checked_add(binary_chunk_bytes))
                .ok_or("GLB BIN chunk end offset overflow")?;
            if bytes
                .get(padding_start..padding_end)
                .is_none_or(|padding| padding.iter().any(|byte| *byte != 0))
            {
                return Err("GLB BIN chunk padding must contain zero bytes".into());
            }
        } else {
            return Err(format!(
                "GLB buffer {index} has no embedded or data URI source"
            ));
        }
    }
    if seen_binary_chunk {
        let Some(first_buffer) = buffers.first() else {
            return Err("GLB contains a BIN chunk but declares no buffers".into());
        };
        if first_buffer.get("uri").is_some() {
            return Err("GLB BIN chunk cannot accompany a URI-backed first buffer".into());
        }
    }
    let buffer_views = document
        .get("bufferViews")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for (index, view) in buffer_views.iter().enumerate() {
        let buffer_index = view
            .get("buffer")
            .and_then(Value::as_u64)
            .ok_or_else(|| format!("GLB bufferView {index} has no valid buffer index"))?;
        let buffer_index = usize::try_from(buffer_index)
            .map_err(|_| format!("GLB bufferView {index} buffer index is out of range"))?;
        let Some(buffer) = buffers.get(buffer_index) else {
            return Err(format!(
                "GLB bufferView {index} references missing buffer {buffer_index}"
            ));
        };
        let buffer_length = buffer
            .get("byteLength")
            .and_then(Value::as_u64)
            .ok_or_else(|| format!("GLB buffer {buffer_index} has no valid byteLength"))?;
        let offset = view.get("byteOffset").and_then(Value::as_u64).unwrap_or(0);
        let length = view
            .get("byteLength")
            .and_then(Value::as_u64)
            .ok_or_else(|| format!("GLB bufferView {index} has no valid byteLength"))?;
        if offset % 4 != 0 {
            return Err(format!(
                "GLB bufferView {index} byteOffset must be aligned to four bytes"
            ));
        }
        if let Some(stride) = view.get("byteStride") {
            let stride = stride
                .as_u64()
                .ok_or_else(|| format!("GLB bufferView {index} has an invalid byteStride"))?;
            if !(4..=252).contains(&stride) || stride % 4 != 0 {
                return Err(format!(
                    "GLB bufferView {index} byteStride must be a multiple of four between 4 and 252"
                ));
            }
        }
        if offset
            .checked_add(length)
            .is_none_or(|end| end > buffer_length)
        {
            return Err(format!(
                "GLB bufferView {index} exceeds its referenced buffer"
            ));
        }
    }
    let images = document
        .get("images")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for (index, image) in images.iter().enumerate() {
        let has_uri = image.get("uri").is_some();
        let has_buffer_view = image.get("bufferView").is_some();
        if has_uri == has_buffer_view {
            return Err(format!(
                "GLB image {index} must specify exactly one of uri or bufferView"
            ));
        }
        if has_uri {
            let uri = image
                .get("uri")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("GLB image {index} has an invalid URI"))?;
            if !uri.starts_with("data:") {
                return Err(format!(
                    "GLB image {index} references external texture URI '{uri}'"
                ));
            }
            data_uri_payload_length(uri)
                .map_err(|error| format!("GLB image {index} data URI is invalid: {error}"))?;
        } else {
            let view = image
                .get("bufferView")
                .and_then(Value::as_u64)
                .ok_or_else(|| format!("GLB image {index} has an invalid bufferView index"))?;
            let view = usize::try_from(view)
                .map_err(|_| format!("GLB image {index} bufferView index is out of range"))?;
            if image.get("mimeType").and_then(Value::as_str).is_none() {
                return Err(format!(
                    "GLB image {index} backed by a bufferView must declare mimeType"
                ));
            }
            if view >= buffer_views.len() {
                return Err(format!(
                    "GLB image {index} references missing bufferView {view}"
                ));
            }
        }
    }
    let textures = document
        .get("textures")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for (index, texture) in textures.iter().enumerate() {
        let source = texture
            .get("source")
            .or_else(|| texture.pointer("/extensions/KHR_texture_basisu/source"))
            .and_then(Value::as_u64)
            .ok_or_else(|| format!("GLB texture {index} has no supported image source"))?;
        if source as usize >= images.len() {
            return Err(format!(
                "GLB texture {index} references a missing image source"
            ));
        }
    }
    let materials = document
        .get("materials")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for (index, material) in materials.iter().enumerate() {
        let texture_indices = [
            material.pointer("/pbrMetallicRoughness/baseColorTexture/index"),
            material.pointer("/pbrMetallicRoughness/metallicRoughnessTexture/index"),
            material.pointer("/normalTexture/index"),
            material.pointer("/occlusionTexture/index"),
            material.pointer("/emissiveTexture/index"),
        ];
        for texture_index in texture_indices
            .into_iter()
            .flatten()
            .filter_map(Value::as_u64)
        {
            if texture_index as usize >= textures.len() {
                return Err(format!(
                    "GLB material {index} references missing texture {texture_index}"
                ));
            }
        }
    }
    let digest = format!("{:x}", Sha256::digest(bytes));
    Ok(json!({
        "valid":true,"container":"glTF Binary","version":version,"asset_version":asset_version,
        "byte_length":bytes.len(),"json_chunk_bytes":json_chunk_bytes,
        "binary_chunk_bytes":binary_chunk_bytes,"chunk_count":chunk_count,
        "buffer_count":buffers.len(),"buffer_view_count":buffer_views.len(),
        "image_count":images.len(),"texture_count":textures.len(),"material_count":materials.len(),
        "sha256":digest
    }))
}

fn validate_glb_file(path: &Path) -> Result<Value, String> {
    let metadata = fs::metadata(path).map_err(|error| format!("Read GLB metadata: {error}"))?;
    if !metadata.is_file() || metadata.len() < 20 || metadata.len() > 128 * 1024 * 1024 {
        return Err("GLB must be a regular file between 20 bytes and 128 MiB".into());
    }
    let bytes = fs::read(path).map_err(|error| format!("Read GLB bytes: {error}"))?;
    validate_glb_bytes(&bytes)
}

fn store_content_addressed_glb(
    root: &Path,
    work: &Path,
    asset: &Path,
    validation: &Value,
) -> Result<Value, String> {
    let digest = validation
        .get("sha256")
        .and_then(Value::as_str)
        .filter(|digest| digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .ok_or("Validated GLB has no valid SHA-256 digest")?;
    let store_dir = root.join(".crai").join("assets").join("sha256");
    fs::create_dir_all(&store_dir)
        .map_err(|error| format!("Create content-addressed asset store: {error}"))?;
    let canonical_root = fs::canonicalize(root).map_err(|error| error.to_string())?;
    let canonical_store_dir = fs::canonicalize(&store_dir).map_err(|error| error.to_string())?;
    if !canonical_store_dir.starts_with(&canonical_root) {
        return Err("Content-addressed asset store escaped the registered project root".into());
    }
    let canonical_asset = fs::canonicalize(asset)
        .map_err(|error| format!("Resolve generated GLB before storing: {error}"))?;
    if !canonical_asset.starts_with(&canonical_root) || !canonical_asset.is_file() {
        return Err("Generated GLB resolves outside the registered project root".into());
    }

    let stored = canonical_store_dir.join(format!("{digest}.glb"));
    // Snapshot the source before publishing it. Re-validate the snapshot so a
    // concurrent modification cannot put bytes under a digest for other bytes.
    let snapshot = canonical_store_dir.join(format!(".{digest}.{}.tmp", Uuid::new_v4()));
    let snapshot_result = (|| -> Result<(), String> {
        let mut source = File::open(&canonical_asset)
            .map_err(|error| format!("Open generated GLB snapshot source: {error}"))?;
        let mut destination = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&snapshot)
            .map_err(|error| format!("Create immutable GLB snapshot: {error}"))?;
        io::copy(&mut source, &mut destination)
            .map_err(|error| format!("Copy generated GLB snapshot: {error}"))?;
        destination
            .sync_all()
            .map_err(|error| format!("Flush generated GLB snapshot: {error}"))?;
        drop(destination);
        let snapshot_validation = validate_glb_file(&snapshot)?;
        if snapshot_validation.get("sha256").and_then(Value::as_str) != Some(digest) {
            return Err(
                "Generated GLB changed after validation; content digest does not match".into(),
            );
        }
        Ok(())
    })();
    if let Err(error) = snapshot_result {
        let _ = fs::remove_file(&snapshot);
        return Err(error);
    }

    // Publish with a same-volume hard link. Creation is atomic and never
    // overwrites an existing digest, even when multiple workers race.
    let (existed, published) = match fs::hard_link(&snapshot, &stored) {
        Ok(()) => (false, true),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (true, false),
        Err(error) => {
            let _ = fs::remove_file(&snapshot);
            return Err(format!(
                "Atomically publish content-addressed GLB (hard links are required): {error}"
            ));
        }
    };
    let _ = fs::remove_file(&snapshot);

    let canonical_stored =
        fs::canonicalize(&stored).map_err(|error| format!("Resolve stored GLB source: {error}"))?;
    if !canonical_stored.starts_with(&canonical_root) || !canonical_stored.is_file() {
        return Err("Stored GLB resolves outside the registered project".into());
    }
    let stored_validation = validate_glb_file(&canonical_stored)?;
    if stored_validation.get("sha256").and_then(Value::as_str) != Some(digest) {
        return Err("Existing content-addressed GLB failed digest verification".into());
    }

    let replacement = work.join(format!(".asset-{digest}-{}.tmp", Uuid::new_v4()));
    let linked = fs::hard_link(&canonical_stored, &replacement).is_ok();
    if !linked {
        fs::copy(&canonical_stored, &replacement)
            .map_err(|error| format!("Prepare deduplicated GLB: {error}"))?;
        let replacement_validation = validate_glb_file(&replacement)?;
        if replacement_validation.get("sha256").and_then(Value::as_str) != Some(digest) {
            let _ = fs::remove_file(&replacement);
            return Err("Copied GLB failed content digest verification".into());
        }
    }
    fs::remove_file(asset)
        .map_err(|error| format!("Replace generated GLB with content-addressed asset: {error}"))?;
    if let Err(error) = fs::rename(&replacement, asset) {
        let _ = fs::copy(&canonical_stored, asset);
        let _ = fs::remove_file(&replacement);
        return Err(format!("Finalize content-addressed GLB: {error}"));
    }
    let mut report = validation.clone();
    report["content_store_path"] = json!(stored
        .strip_prefix(&canonical_root)
        .map(|path| path.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| stored.to_string_lossy().to_string()));
    report["content_store_hit"] = json!(existed);
    report["deduplicated"] = json!(existed && linked);
    report["storage_strategy"] = json!(if linked {
        "ntfs_or_filesystem_hard_link"
    } else {
        "verified_copy_fallback"
    });
    report["content_store_published"] = json!(published);
    Ok(report)
}

fn safe_job_dir(root: &Path, job_id: &str) -> Result<PathBuf, String> {
    if job_id.is_empty() || !job_id.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
        return Err("Invalid job identifier".into());
    }
    let work = root.join(".crai").join("jobs").join(job_id);
    fs::create_dir_all(&work).map_err(|e| format!("Create job directory: {e}"))?;
    let canonical_root = fs::canonicalize(root).map_err(|e| e.to_string())?;
    let canonical_work = fs::canonicalize(&work).map_err(|e| e.to_string())?;
    if !canonical_work.starts_with(&canonical_root) {
        return Err("Job work directory escaped registered root".into());
    }
    Ok(canonical_work)
}
async fn upload_artifact(
    client: &Client,
    config: &Config,
    job_id: &str,
    path: &Path,
    filename: &str,
    content_type: &str,
) -> Result<(), String> {
    const MAX_ARTIFACT_BYTES: u64 = 128 * 1024 * 1024;
    let file = tokio::fs::File::open(path)
        .await
        .map_err(|error| format!("Open artifact for upload: {error}"))?;
    let metadata = file
        .metadata()
        .await
        .map_err(|error| format!("Read artifact metadata: {error}"))?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > MAX_ARTIFACT_BYTES {
        return Err(format!(
            "Artifact size outside allowed range: {}",
            path.display()
        ));
    }
    // Bound the actual stream as well as the initial metadata. The file may
    // grow after metadata is read, so an unbounded read could exceed the limit.
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(MAX_ARTIFACT_BYTES + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|error| format!("Read artifact for upload: {error}"))?;
    if bytes.is_empty() || bytes.len() as u64 > MAX_ARTIFACT_BYTES {
        return Err(format!(
            "Artifact changed beyond the upload size limit: {}",
            path.display()
        ));
    }
    let response = client
        .post(format!(
            "{}/api/asset-agent/jobs/{job_id}/artifacts/{filename}",
            config.backend_url
        ))
        .header("x-crai-agent-token", &config.token)
        .header("content-type", content_type)
        .body(bytes)
        .send()
        .await
        .map_err(|e| format!("Artifact upload failed: {e}"))?;
    let status = response.status();
    let body = response.json::<Value>().await.map_err(|e| e.to_string())?;
    if !status.is_success() {
        return Err(body["error"]
            .as_str()
            .unwrap_or("Artifact upload rejected")
            .to_string());
    }
    Ok(())
}
async fn generate_image_to_3d(
    client: &Client,
    config: &Config,
    job: &AgentJob,
    project_root: &Path,
    output_glb: &Path,
) -> Result<(), String> {
    let provider = std::env::var("CRAI_3D_PROVIDER_URL")
        .map_err(|_| "CRAI_3D_PROVIDER_URL is not configured. Start an approved image-to-3D provider and set its URL.".to_string())?;
    let provider = provider.trim().trim_end_matches('/');
    let token = std::env::var("CRAI_3D_PROVIDER_TOKEN").ok();
    let expected_model = std::env::var("CRAI_3D_PROVIDER_MODEL")
        .unwrap_or_else(|_| "stabilityai/stable-fast-3d".to_string());
    if !matches!(expected_model.as_str(), "stabilityai/stable-fast-3d") {
        return Err("CRAI_3D_PROVIDER_MODEL is not an approved provider model".into());
    }
    let relative = job
        .parameters
        .get("reference_image")
        .and_then(Value::as_str)
        .ok_or("image_to_3d job has no reference_image path")?;
    let root = project_root
        .canonicalize()
        .map_err(|e| format!("Resolve Asset Project root: {e}"))?;
    let image_path = root
        .join(relative)
        .canonicalize()
        .map_err(|e| format!("Resolve reference image: {e}"))?;
    if !image_path.starts_with(&root) {
        return Err(
            "Reference image resolves outside the registered Asset Project directory".into(),
        );
    }
    let metadata =
        fs::metadata(&image_path).map_err(|e| format!("Read reference image metadata: {e}"))?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > 20 * 1024 * 1024 {
        return Err("Reference image must be a non-empty file no larger than 20 MiB".into());
    }
    let extension = image_path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let mime = match extension.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        _ => return Err("Reference image must be PNG, JPG, JPEG, or WebP".into()),
    };
    let image = fs::read(&image_path).map_err(|e| format!("Read reference image: {e}"))?;
    let default_resolution = if expected_model == "stabilityai/stable-fast-3d" {
        1024
    } else {
        512
    };
    let resolution = job
        .parameters
        .get("resolution")
        .and_then(Value::as_u64)
        .unwrap_or(default_resolution)
        .clamp(512, 1024);
    let decimation = job
        .parameters
        .get("decimation_target")
        .and_then(Value::as_u64)
        .unwrap_or(500_000)
        .clamp(100_000, 1_000_000);
    let remesh = job
        .parameters
        .get("remesh_option")
        .and_then(Value::as_str)
        .unwrap_or("none");
    if !matches!(remesh, "none" | "triangle" | "quad") {
        return Err("remesh_option must be none, triangle, or quad".into());
    }

    let mut health = client.get(format!("{provider}/health"));
    if let Some(token) = token.as_deref() {
        health = health.header("X-CRAI-Provider-Token", token);
    }
    let health_response = health
        .send()
        .await
        .map_err(|e| format!("Connect to 3D provider health endpoint: {e}"))?;
    if !health_response.status().is_success() {
        return Err(format!(
            "3D provider is not healthy: HTTP {}",
            health_response.status()
        ));
    }
    let health_data = health_response
        .json::<Value>()
        .await
        .map_err(|e| format!("Invalid 3D provider health response: {e}"))?;
    if health_data.get("ready").and_then(Value::as_bool) != Some(true) {
        return Err("3D provider reports that its model is not ready".into());
    }
    if health_data.get("model").and_then(Value::as_str) != Some(expected_model.as_str()) {
        return Err(format!(
            "Configured 3D provider model does not match CRAI_3D_PROVIDER_MODEL={expected_model}"
        ));
    }

    let mut request = client
        .post(format!("{provider}/generate"))
        .header("Content-Type", mime)
        .header("X-CRAI-Resolution", resolution.to_string())
        .header("X-CRAI-Decimation-Target", decimation.to_string())
        .header("X-CRAI-Remesh", remesh)
        .header("X-CRAI-Request-Id", job.id.as_str())
        .body(image);
    if let Some(token) = token.as_deref() {
        request = request.header("X-CRAI-Provider-Token", token);
    }
    let mut send_future = Box::pin(request.send());
    let response = loop {
        tokio::select! {
            result = &mut send_future => {
                break result.map_err(|e| format!("3D generation request failed: {e}"))?;
            }
            _ = sleep(Duration::from_secs(2)) => {
                let cancel_response = api(client, config, &format!("/api/asset-agent/jobs/{}/cancel-status", job.id)).send().await;
                if let Ok(cancel_response) = cancel_response {
                    if cancel_response.status().is_success() {
                        if let Ok(state) = cancel_response.json::<Value>().await {
                            if state.get("cancelled").and_then(Value::as_bool) == Some(true) {
                                return Err("Image-to-3D generation cancelled by user".into());
                            }
                        }
                    }
                }
            }
        }
    };
    if !response.status().is_success() {
        let status = response.status();
        let detail = response.text().await.unwrap_or_default();
        return Err(format!(
            "3D provider rejected generation (HTTP {status}): {}",
            detail.chars().take(1000).collect::<String>()
        ));
    }
    let returned_model = response
        .headers()
        .get("X-CRAI-Model")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    if returned_model != expected_model.as_str() {
        return Err("3D provider output model identity is missing or does not match the configured provider".into());
    }
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    if !content_type.contains("model/gltf-binary")
        && !content_type.contains("application/octet-stream")
    {
        return Err(format!(
            "3D provider returned unexpected content type: {content_type}"
        ));
    }
    if response
        .content_length()
        .is_some_and(|length| length > 128 * 1024 * 1024)
    {
        return Err("Generated GLB exceeds the 128 MiB output limit".into());
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|e| format!("Read 3D provider output: {e}"))?;
    if bytes.len() > 128 * 1024 * 1024 {
        return Err("Generated GLB exceeds the 128 MiB output limit".into());
    }
    if bytes.len() < 12 || &bytes[..4] != b"glTF" {
        return Err("3D provider output is not a valid GLB header".into());
    }
    let version = u32::from_le_bytes(
        bytes[4..8]
            .try_into()
            .map_err(|_| "Invalid GLB version bytes")?,
    );
    let declared_length = u32::from_le_bytes(
        bytes[8..12]
            .try_into()
            .map_err(|_| "Invalid GLB length bytes")?,
    ) as usize;
    if version != 2 || declared_length != bytes.len() {
        return Err(format!("Invalid GLB header: version={version}, declared_length={declared_length}, actual_length={}", bytes.len()));
    }
    fs::write(output_glb, &bytes).map_err(|e| format!("Write generated GLB: {e}"))?;
    Ok(())
}

struct BevyReloadTempFiles {
    example: PathBuf,
    runtime_module: PathBuf,
    animation_module: PathBuf,
    facial_module: PathBuf,
    asset_copy: PathBuf,
    asset_directory: PathBuf,
}
impl Drop for BevyReloadTempFiles {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.example);
        let _ = fs::remove_file(&self.runtime_module);
        let _ = fs::remove_file(&self.animation_module);
        let _ = fs::remove_file(&self.facial_module);
        let _ = fs::remove_file(&self.asset_copy);
        let _ = fs::remove_dir(&self.asset_directory);
    }
}

fn locked_bevy_version(lockfile: &str) -> Option<String> {
    let marker = "name = \"bevy\"";
    let position = lockfile.find(marker)?;
    let remainder = &lockfile[position + marker.len()..];
    remainder.lines().find_map(|line| {
        let line = line.trim();
        line.strip_prefix("version = \"")
            .and_then(|value| value.strip_suffix('"'))
            .map(str::to_string)
    })
}

fn terminate_worker_leader(child: &mut tokio::process::Child) {
    // The Job Object/process-group guard has already terminated the complete
    // worker tree. This final child kill is a bounded fallback for the leader.
    let _ = child.start_kill();
}

const REQUIRED_GAME_E2E_TESTS: &[&str] = &[
    "crai_e2e_startup",
    "crai_e2e_scene_spawn",
    "crai_e2e_player_input",
    "crai_e2e_gameplay_interaction",
    "crai_e2e_multiplayer_session",
    "crai_e2e_network_replication",
    "crai_e2e_disconnect_reconnect",
    "crai_e2e_deterministic_replay",
    "crai_e2e_visual_qa",
];

fn collect_game_e2e_harnesses(root: &Path) -> Result<Vec<(String, String)>, String> {
    const MAX_GAME_E2E_HARNESSES: usize = 16;
    const MAX_HARNESS_BYTES: usize = 1024 * 1024;
    const MAX_TOTAL_HARNESS_BYTES: usize = 4 * 1024 * 1024;
    let mut pending = vec![(root.to_path_buf(), 0usize)];
    let mut visited = 0usize;
    let mut total_harness_bytes = 0usize;
    let mut harnesses = Vec::new();
    while let Some((directory, depth)) = pending.pop() {
        if depth > 8 {
            continue;
        }
        visited += 1;
        if visited > 10_000 {
            return Err(
                "Game E2E harness discovery exceeded the 10,000-directory safety limit".into(),
            );
        }
        let entries = fs::read_dir(&directory)
            .map_err(|error| format!("Read project directory {}: {error}", directory.display()))?;
        for entry in entries {
            let entry = entry.map_err(|error| format!("Enumerate project directory: {error}"))?;
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            let file_type = entry
                .file_type()
                .map_err(|error| format!("Inspect {}: {error}", path.display()))?;
            if file_type.is_dir() {
                if matches!(
                    name.as_str(),
                    ".git"
                        | "target"
                        | "node_modules"
                        | ".venv"
                        | "venv"
                        | "vendor"
                        | ".idea"
                        | ".vscode"
                ) {
                    continue;
                }
                pending.push((path, depth + 1));
                continue;
            }
            if file_type.is_file()
                && name == "crai_e2e.rs"
                && path
                    .parent()
                    .and_then(Path::file_name)
                    .is_some_and(|value| value.to_string_lossy() == "tests")
            {
                if harnesses.len() >= MAX_GAME_E2E_HARNESSES {
                    return Err(
                        "Game E2E harness discovery exceeded the 16-file safety limit".into(),
                    );
                }
                let file = File::open(&path).map_err(|error| {
                    format!("Open Game E2E harness {}: {error}", path.display())
                })?;
                let mut bytes = Vec::new();
                file.take((MAX_HARNESS_BYTES + 1) as u64)
                    .read_to_end(&mut bytes)
                    .map_err(|error| {
                        format!("Read Game E2E harness {}: {error}", path.display())
                    })?;
                if bytes.len() > MAX_HARNESS_BYTES {
                    return Err(format!(
                        "Game E2E harness {} exceeds the 1 MiB per-file limit",
                        path.display()
                    ));
                }
                total_harness_bytes = total_harness_bytes
                    .checked_add(bytes.len())
                    .ok_or("Game E2E harness byte count overflow")?;
                if total_harness_bytes > MAX_TOTAL_HARNESS_BYTES {
                    return Err("Game E2E harnesses exceed the 4 MiB total safety limit".into());
                }
                let source = String::from_utf8(bytes).map_err(|error| {
                    format!(
                        "Game E2E harness {} is not valid UTF-8: {error}",
                        path.display()
                    )
                })?;
                let relative = path
                    .strip_prefix(root)
                    .map_err(|error| error.to_string())?
                    .to_string_lossy()
                    .replace('\\', "/");
                harnesses.push((relative, source));
            }
        }
    }
    harnesses.sort_by(|left, right| left.0.cmp(&right.0));
    Ok(harnesses)
}

fn mask_rust_comments_and_literals(source: &str) -> String {
    let bytes = source.as_bytes();
    let mut masked = bytes.to_vec();
    let mut index = 0usize;
    while index < bytes.len() {
        if index + 1 < bytes.len() && bytes[index] == b'/' && bytes[index + 1] == b'/' {
            let start = index;
            while index < bytes.len() && bytes[index] != b'\n' {
                index += 1;
            }
            for byte in &mut masked[start..index] {
                *byte = b' ';
            }
            continue;
        }
        if index + 1 < bytes.len() && bytes[index] == b'/' && bytes[index + 1] == b'*' {
            let start = index;
            index += 2;
            let mut depth = 1usize;
            while index < bytes.len() && depth > 0 {
                if index + 1 < bytes.len() && bytes[index] == b'/' && bytes[index + 1] == b'*' {
                    depth += 1;
                    index += 2;
                } else if index + 1 < bytes.len()
                    && bytes[index] == b'*'
                    && bytes[index + 1] == b'/'
                {
                    depth -= 1;
                    index += 2;
                } else {
                    index += 1;
                }
            }
            for byte in &mut masked[start..index] {
                if *byte != b'\n' {
                    *byte = b' ';
                }
            }
            continue;
        }
        let raw_prefix = if bytes[index] == b'r' {
            Some(index)
        } else if index + 1 < bytes.len() && bytes[index] == b'b' && bytes[index + 1] == b'r' {
            Some(index + 1)
        } else {
            None
        };
        if let Some(prefix) = raw_prefix {
            let mut quote = prefix + 1;
            while quote < bytes.len() && bytes[quote] == b'#' {
                quote += 1;
            }
            if quote < bytes.len() && bytes[quote] == b'"' {
                let hashes = quote - prefix - 1;
                let start = index;
                index = quote + 1;
                while index < bytes.len() {
                    if bytes[index] == b'"'
                        && index + hashes < bytes.len()
                        && bytes[index + 1..=index + hashes]
                            .iter()
                            .all(|byte| *byte == b'#')
                    {
                        index += hashes + 1;
                        break;
                    }
                    index += 1;
                }
                for byte in &mut masked[start..index] {
                    if *byte != b'\n' {
                        *byte = b' ';
                    }
                }
                continue;
            }
        }
        let quote_index = if bytes[index] == b'"' {
            Some(index)
        } else if index + 1 < bytes.len() && bytes[index] == b'b' && bytes[index + 1] == b'"' {
            Some(index + 1)
        } else {
            None
        };
        if let Some(quote) = quote_index {
            let start = index;
            index = quote + 1;
            while index < bytes.len() {
                if bytes[index] == b'\\' {
                    index = (index + 2).min(bytes.len());
                    continue;
                }
                if bytes[index] == b'"' {
                    index += 1;
                    break;
                }
                index += 1;
            }
            for byte in &mut masked[start..index] {
                if *byte != b'\n' {
                    *byte = b' ';
                }
            }
            continue;
        }
        if bytes[index] == b'\'' {
            let start = index;
            let mut cursor = index + 1;
            let mut escaped = false;
            while cursor < bytes.len() && cursor - start <= 12 && bytes[cursor] != b'\n' {
                if !escaped && bytes[cursor] == b'\\' {
                    escaped = true;
                    cursor += 1;
                    continue;
                }
                if !escaped && bytes[cursor] == b'\'' {
                    cursor += 1;
                    break;
                }
                escaped = false;
                cursor += 1;
            }
            if cursor > start + 1 && bytes.get(cursor - 1) == Some(&b'\'') {
                for byte in &mut masked[start..cursor] {
                    if *byte != b'\n' {
                        *byte = b' ';
                    }
                }
                index = cursor;
                continue;
            }
        }
        index += 1;
    }
    String::from_utf8(masked).expect("masking preserves valid UTF-8")
}

fn has_nontrivial_game_e2e_assertion(body: &str) -> bool {
    fn split_top_level_arguments(value: &str) -> Vec<&str> {
        let bytes = value.as_bytes();
        let mut arguments = Vec::new();
        let mut depth = 0usize;
        let mut start = 0usize;
        for (index, byte) in bytes.iter().enumerate() {
            match byte {
                b'(' | b'[' | b'{' => depth += 1,
                b')' | b']' | b'}' => depth = depth.saturating_sub(1),
                b',' if depth == 0 => {
                    arguments.push(value[start..index].trim());
                    start = index + 1;
                }
                _ => {}
            }
        }
        arguments.push(value[start..].trim());
        arguments
    }

    fn has_runtime_identifier(expression: &str) -> bool {
        expression
            .split(|character: char| !(character.is_ascii_alphanumeric() || character == '_'))
            .filter(|token| !token.is_empty())
            .any(|token| {
                !matches!(token, "true" | "false" | "None" | "null")
                    && !token.chars().all(|character| character.is_ascii_digit())
            })
    }

    for (macro_name, required_arguments) in [
        ("assert!", 1usize),
        ("assert_eq!", 2usize),
        ("assert_ne!", 2usize),
    ] {
        let mut cursor = 0usize;
        while let Some(relative) = body[cursor..].find(macro_name) {
            let start = cursor + relative + macro_name.len();
            if body.as_bytes().get(start) != Some(&b'(') {
                cursor = start;
                continue;
            }
            let mut depth = 1usize;
            let mut end = start + 1;
            while end < body.len() && depth > 0 {
                match body.as_bytes()[end] {
                    b'(' => depth += 1,
                    b')' => depth -= 1,
                    _ => {}
                }
                end += 1;
            }
            if depth != 0 {
                break;
            }
            let arguments = split_top_level_arguments(&body[start + 1..end - 1]);
            if arguments.len() >= required_arguments {
                let left_is_runtime = has_runtime_identifier(arguments[0]);
                if required_arguments == 1 && left_is_runtime {
                    return true;
                }
                if required_arguments == 2 {
                    let right_is_runtime = has_runtime_identifier(arguments[1]);
                    if left_is_runtime && right_is_runtime && arguments[0] != arguments[1] {
                        return true;
                    }
                }
            }
            cursor = end;
        }
    }
    false
}

fn game_e2e_body_is_meaningful(category: &str, body: &str) -> bool {
    let body = body.to_ascii_lowercase();
    if !has_nontrivial_game_e2e_assertion(&body) {
        return false;
    }
    match category {
        "crai_e2e_startup" => body.contains("app") || body.contains("plugin"),
        "crai_e2e_scene_spawn" => body.contains("spawn") && body.contains("entity"),
        "crai_e2e_player_input" => body.contains("input") || body.contains("key"),
        "crai_e2e_gameplay_interaction" => {
            body.contains("interact") || body.contains("collision") || body.contains("trigger")
        }
        "crai_e2e_multiplayer_session" => {
            body.contains("connect") || body.contains("peer") || body.contains("session")
        }
        "crai_e2e_network_replication" => {
            body.contains("replicat") || body.contains("sync") || body.contains("authoritative")
        }
        "crai_e2e_disconnect_reconnect" => {
            body.contains("disconnect") && body.contains("reconnect")
        }
        "crai_e2e_deterministic_replay" => body.contains("replay") && body.contains("hash"),
        "crai_e2e_visual_qa" => {
            (body.contains("screenshot") || body.contains("capture_frame"))
                && ["pixel", "image_diff", "perceptual", "ssim", "psnr", "color"]
                    .iter()
                    .any(|signal| body.contains(signal))
        }
        _ => false,
    }
}

fn required_game_e2e_test_functions(source: &str) -> BTreeSet<String> {
    let sanitized = mask_rust_comments_and_literals(source);
    let mut found = BTreeSet::new();
    let mut cursor = 0usize;

    // Inspect the attribute region immediately preceding each function. This
    // handles both compact one-line tests and conventional multi-line Rust
    // attributes while ignoring comments and string literals.
    while let Some(relative_position) = sanitized[cursor..].find("fn ") {
        let function_position = cursor + relative_position;
        let previous = function_position
            .checked_sub(1)
            .and_then(|position| sanitized.as_bytes().get(position))
            .copied();
        if previous.is_some_and(|byte| byte.is_ascii_alphanumeric() || byte == b'_') {
            cursor = function_position + 3;
            continue;
        }

        let name_start = function_position + 3;
        let name_end = sanitized[name_start..]
            .find(|character: char| !(character.is_ascii_alphanumeric() || character == '_'))
            .map(|offset| name_start + offset)
            .unwrap_or(sanitized.len());
        if name_end <= name_start {
            cursor = name_start;
            continue;
        }

        let name = &sanitized[name_start..name_end];
        // The required entries describe coverage categories, while real test
        // functions normally add a descriptive suffix (for example,
        // crai_e2e_startup_boots_game_plugin). Match the category prefix at an
        // identifier boundary and record the canonical category name.
        let required_category = REQUIRED_GAME_E2E_TESTS.iter().copied().find(|required| {
            name == *required
                || name
                    .strip_prefix(*required)
                    .is_some_and(|suffix| suffix.starts_with('_'))
        });
        if let Some(required_category) = required_category {
            let attribute_start = sanitized[..function_position]
                .rfind('}')
                .map(|position| position + 1)
                .unwrap_or(0);
            let attributes = &sanitized[attribute_start..function_position];
            let has_test = attributes.contains("#[test]") || attributes.contains("#[tokio::test]");
            let ignored = attributes.contains("#[ignore");
            let body_start = sanitized[name_end..]
                .find('{')
                .map(|offset| name_end + offset);
            let body = body_start.and_then(|start| {
                let mut depth = 0usize;
                for (offset, byte) in sanitized.as_bytes()[start..].iter().enumerate() {
                    match byte {
                        b'{' => depth += 1,
                        b'}' => {
                            depth = depth.saturating_sub(1);
                            if depth == 0 {
                                return Some(&sanitized[start..=start + offset]);
                            }
                        }
                        _ => {}
                    }
                }
                None
            });
            if has_test
                && !ignored
                && body.is_some_and(|body| game_e2e_body_is_meaningful(required_category, body))
            {
                found.insert(required_category.to_string());
            }
        }

        cursor = name_end;
    }

    found
}

fn validate_game_e2e_harness(root: &Path) -> Result<(Vec<String>, Vec<&'static str>), String> {
    let harnesses = collect_game_e2e_harnesses(root)?;
    if harnesses.is_empty() {
        return Err("game_e2e requires a project-owned tests/crai_e2e.rs integration target in a workspace package".into());
    }
    let mut found = BTreeSet::new();
    for (_, source) in &harnesses {
        found.extend(required_game_e2e_test_functions(source));
    }
    let missing: Vec<&str> = REQUIRED_GAME_E2E_TESTS
        .iter()
        .copied()
        .filter(|required| !found.contains(*required))
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "Game E2E harness is missing required test functions or test attributes: {}",
            missing.join(", ")
        ));
    }
    Ok((
        harnesses.into_iter().map(|(path, _)| path).collect(),
        REQUIRED_GAME_E2E_TESTS.to_vec(),
    ))
}

async fn run_toolchain_project_job(
    client: &Client,
    config: &Config,
    job: AgentJob,
) -> Result<(), String> {
    let root = PathBuf::from(
        config
            .directories
            .get(&config.asset_project_id)
            .ok_or("No local directory registered for this Asset Project")?,
    )
    .canonicalize()
    .map_err(|e| format!("Resolve project root: {e}"))?;
    let mut game_e2e_harnesses = Vec::new();
    let mut game_e2e_coverage: Vec<&'static str> = Vec::new();

    let mut command = match job.job_type.as_str() {
        "cargo_test" | "cargo_build" | "cargo_run" | "game_e2e" => {
            let manifest = fs::read_to_string(root.join("Cargo.toml"))
                .map_err(|e| format!("Read project Cargo.toml: {e}"))?;
            if !manifest.contains("[package]") && !manifest.contains("[workspace]") {
                return Err("Cargo execution requires a package or workspace Cargo.toml".into());
            }
            if !root.join("Cargo.lock").is_file() {
                return Err("Cargo execution requires an existing Cargo.lock; CRAI will not create or modify it".into());
            }
            let mut command = AsyncCommand::new("cargo");
            match job.job_type.as_str() {
                "cargo_test" => {
                    command.args(["test", "--locked", "--workspace"]);
                }
                "game_e2e" => {
                    let (harnesses, coverage) = validate_game_e2e_harness(&root)?;
                    game_e2e_harnesses = harnesses;
                    game_e2e_coverage = coverage;
                    command.args([
                        "test",
                        "--locked",
                        "--workspace",
                        "--test",
                        "crai_e2e",
                        "--",
                        "--nocapture",
                    ]);
                }
                "cargo_build" => {
                    command.args(["build", "--locked", "--workspace"]);
                }
                "cargo_run" => {
                    let binary = job
                        .parameters
                        .get("binary")
                        .and_then(Value::as_str)
                        .ok_or("cargo_run job has no binary name")?;
                    if binary.is_empty()
                        || binary.len() > 64
                        || !binary
                            .chars()
                            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
                    {
                        return Err("Invalid cargo_run binary name".into());
                    }
                    let args = job
                        .parameters
                        .get("args")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    if args.len() > 16 {
                        return Err("cargo_run accepts at most 16 arguments".into());
                    }
                    let mut parsed_args = Vec::new();
                    for value in args {
                        let argument = value
                            .as_str()
                            .ok_or("cargo_run arguments must be strings")?;
                        if argument.len() > 256 {
                            return Err("cargo_run argument exceeds 256 bytes".into());
                        }
                        parsed_args.push(argument.to_string());
                    }
                    command
                        .arg("run")
                        .arg("--locked")
                        .arg("--bin")
                        .arg(binary)
                        .arg("--");
                    command.args(parsed_args.iter().map(String::as_str));
                }
                _ => unreachable!(),
            }
            command
        }
        "npm_build" | "npm_lint" | "npm_test" => {
            if !root.join("package.json").is_file() {
                return Err("npm jobs require package.json at the registered project root".into());
            }
            if !root.join("package-lock.json").is_file()
                && !root.join("npm-shrinkwrap.json").is_file()
            {
                return Err("npm jobs require package-lock.json or npm-shrinkwrap.json; dependency installation is not performed by CRAI".into());
            }
            let mut command = AsyncCommand::new("npm");
            match job.job_type.as_str() {
                "npm_build" => {
                    command.args(["run", "build"]);
                }
                "npm_lint" => {
                    command.args(["run", "lint"]);
                }
                "npm_test" => {
                    command.args(["test"]);
                }
                _ => unreachable!(),
            }
            command
        }
        "python_test" => {
            if !root.join("pyproject.toml").is_file()
                && !root.join("pytest.ini").is_file()
                && !root.join("setup.cfg").is_file()
                && !root.join("tests").is_dir()
            {
                return Err("Python test jobs require pyproject.toml, pytest.ini, setup.cfg, or a tests directory".into());
            }
            let mut command = AsyncCommand::new("python");
            command.args(["-m", "pytest", "-q", "-p", "no:cacheprovider"]);
            command
        }
        _ => return Err(format!("Unsupported toolchain job: {}", job.job_type)),
    };

    let command_description = match job.job_type.as_str() {
        "cargo_test" => "cargo test --locked --workspace".to_string(),
        "game_e2e" => "cargo test --locked --workspace --test crai_e2e -- --nocapture".to_string(),
        "cargo_build" => "cargo build --locked --workspace".to_string(),
        "cargo_run" => {
            "cargo run --locked --bin <validated-binary> -- <validated-arguments>".to_string()
        }
        "npm_build" => "npm run build".to_string(),
        "npm_lint" => "npm run lint".to_string(),
        "npm_test" => "npm test".to_string(),
        "python_test" => "python -m pytest -q -p no:cacheprovider".to_string(),
        _ => unreachable!(),
    };

    let work = safe_job_dir(&root, &job.id)?;
    let stdout_path = work.join("toolchain.stdout.log");
    let stderr_path = work.join("toolchain.stderr.log");
    let stdout_file = File::create(&stdout_path).map_err(|e| e.to_string())?;
    let stderr_file = File::create(&stderr_path).map_err(|e| e.to_string())?;
    command
        .current_dir(&root)
        .env("CARGO_TERM_COLOR", "never")
        .env("CI", "1")
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file))
        .kill_on_drop(true);
    let (mut child, job_guard) =
        spawn_sandboxed_async(command, "Launch approved toolchain command").await?;
    let started = tokio::time::Instant::now();
    let mut cancelled = false;
    let mut timed_out = false;
    let status = loop {
        if started.elapsed() >= Duration::from_secs(900) {
            timed_out = true;
            windows_job::terminate(job_guard.as_ref());
            terminate_worker_leader(&mut child);
            break child
                .wait()
                .await
                .map_err(|e| format!("Wait for timed-out toolchain process: {e}"))?;
        }
        let completed = tokio::select! {
            result = child.wait() => Some(result),
            _ = sleep(Duration::from_secs(2)) => None,
        };
        if let Some(result) = completed {
            let status = result.map_err(|e| format!("Wait for toolchain process: {e}"))?;
            windows_job::terminate(job_guard.as_ref());
            terminate_worker_leader(&mut child);
            break status;
        }
        let response = api(
            client,
            config,
            &format!("/api/asset-agent/jobs/{}/cancel-status", job.id),
        )
        .send()
        .await;
        if let Ok(response) = response {
            if response.status().is_success() {
                if let Ok(state) = response.json::<Value>().await {
                    if state.get("cancelled").and_then(Value::as_bool) == Some(true) {
                        cancelled = true;
                        windows_job::terminate(job_guard.as_ref());
                        terminate_worker_leader(&mut child);
                        break child
                            .wait()
                            .await
                            .map_err(|e| format!("Wait after toolchain cancellation: {e}"))?;
                    }
                }
            }
        }
    };
    let log = format!(
        "{}{}",
        read_tail(&stdout_path, 6000),
        read_tail(&stderr_path, 10000)
    );
    let success = status.success() && !cancelled && !timed_out;
    let error = if cancelled {
        Some("Toolchain command cancelled by user".to_string())
    } else if timed_out {
        Some("Toolchain command exceeded the 15-minute timeout".to_string())
    } else if !success {
        Some("Toolchain command exited with a non-zero status".to_string())
    } else {
        None
    };
    let report_filename = "toolchain-report.json";
    let report_path = work.join(&report_filename);
    let report = json!({
        "schema_version": 1,
        "job_id": job.id.clone(),
        "job_type": job.job_type,
        "command": command_description,
        "game_e2e_harnesses": if game_e2e_harnesses.is_empty() { Value::Null } else { json!(game_e2e_harnesses) },
        "game_e2e_coverage": if game_e2e_coverage.is_empty() { Value::Null } else { json!(game_e2e_coverage) },
        "success": success,
        "exit_code": status.code(),
        "timed_out": timed_out,
        "cancelled": cancelled,
        "log_tail": log.clone(),
        "error": error.clone()
    });
    fs::write(
        &report_path,
        serde_json::to_vec_pretty(&report).map_err(|e| e.to_string())?,
    )
    .map_err(|e| format!("Write toolchain execution report: {e}"))?;
    if !cancelled {
        upload_artifact(
            client,
            config,
            &job.id,
            &report_path,
            &report_filename,
            "application/json",
        )
        .await?;
    }
    let relative_report = report_path
        .strip_prefix(&root)
        .ok()
        .map(|path| path.to_string_lossy().replace('\\', "/"));
    post_json(client, config, &format!("/api/asset-agent/jobs/{}/result", job.id), json!({
        "success": success,
        "output_files": if cancelled { Vec::<String>::new() } else { relative_report.into_iter().collect::<Vec<_>>() },
        "blender_version": Value::Null,
        "bevy_version": Value::Null,
        "asset_path": Value::Null,
        "verification_report": report.clone(),
        "timed_out": timed_out,
        "cancelled": cancelled,
        "exit_code": status.code(),
        "log_tail": log,
        "error": error
    })).await?;
    Ok(())
}

fn detect_physics_backend(cargo_toml: &str, lockfile: &str) -> Option<&'static str> {
    let rapier =
        cargo_toml.contains("bevy_rapier3d") && lockfile.contains("name = \"bevy_rapier3d\"");
    let avian = cargo_toml.contains("avian3d") && lockfile.contains("name = \"avian3d\"");
    match (rapier, avian) {
        (true, false) => Some("rapier"),
        (false, true) => Some("avian"),
        _ => None,
    }
}

struct BevyPhysicsTempFile(PathBuf);
impl Drop for BevyPhysicsTempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

async fn run_bevy_physics_check(
    client: &Client,
    config: &Config,
    job: &AgentJob,
    root: &Path,
    work: &Path,
    backend: &str,
    collision_manifest: &[Value],
) -> Result<Value, String> {
    if collision_manifest.is_empty() || collision_manifest.len() > 512 {
        return Err(
            "Physics integration requires between one and 512 collision metadata entries".into(),
        );
    }
    let suffix = Uuid::new_v4().simple().to_string();
    let example_name = format!("crai_asset_physics_check_{suffix}");
    let examples_dir = root.join("examples");
    fs::create_dir_all(&examples_dir)
        .map_err(|error| format!("Create Bevy examples directory: {error}"))?;
    let example_path = examples_dir.join(format!("{example_name}.rs"));
    let _temporary = BevyPhysicsTempFile(example_path.clone());
    let mut source = include_str!("../scripts/bevy_asset_physics_check.rs").to_string();
    let (imports, plugin, entity, runtime_source) = match backend {
        "rapier" => (
            "use bevy_rapier3d::prelude::{Collider, NoUserData, RapierPhysicsPlugin, RigidBody};",
            ".add_plugins(RapierPhysicsPlugin::<NoUserData>::default())",
            "commands.spawn((Name::new(spec.name.clone()), RigidBody::Fixed, Collider::cuboid(spec.half_extents.x, spec.half_extents.y, spec.half_extents.z), Transform { translation: spec.center, rotation: spec.rotation, ..default() }, GlobalTransform::default(), CraiPhysicsEntity));",
            include_str!("../scripts/bevy_asset_runtime_rapier.rs"),
        ),
        "avian" => (
            "use avian3d::prelude::{Collider, PhysicsPlugins, RigidBody};",
            ".add_plugins(PhysicsPlugins::default())",
            "commands.spawn((Name::new(spec.name.clone()), RigidBody::Static, Collider::cuboid(spec.half_extents.x, spec.half_extents.y, spec.half_extents.z), Transform { translation: spec.center, rotation: spec.rotation, ..default() }, GlobalTransform::default(), CraiPhysicsEntity));",
            include_str!("../scripts/bevy_asset_runtime_avian.rs"),
        ),
        _ => return Err(format!("Unsupported Bevy physics backend: {backend}")),
    };
    source = source
        .replace("// CRAI_PHYSICS_IMPORTS", imports)
        .replace("// CRAI_PHYSICS_PLUGIN", plugin)
        .replace("// CRAI_PHYSICS_ENTITY", entity);
    if source.contains("CRAI_PHYSICS_") {
        return Err("Physics harness template contains an unresolved adapter placeholder".into());
    }
    fs::write(&example_path, source)
        .map_err(|error| format!("Write Bevy physics example: {error}"))?;
    let runtime_adapter_path = work.join("bevy_asset_runtime_physics.rs");
    fs::write(&runtime_adapter_path, runtime_source)
        .map_err(|error| format!("Write Bevy physics runtime adapter: {error}"))?;

    let stdout_path = work.join("bevy-physics.stdout.log");
    let stderr_path = work.join("bevy-physics.stderr.log");
    let stdout_file = File::create(&stdout_path).map_err(|error| error.to_string())?;
    let stderr_file = File::create(&stderr_path).map_err(|error| error.to_string())?;
    let mut command = AsyncCommand::new("cargo");
    command
        .arg("run")
        .arg("--locked")
        .arg("--quiet")
        .arg("--example")
        .arg(example_name.as_str())
        .arg("--");
    for (index, entry) in collision_manifest.iter().enumerate() {
        let center = entry
            .get("center")
            .and_then(Value::as_array)
            .ok_or("Collision metadata center must be a 3-value array")?;
        let half = entry
            .get("half_extents")
            .and_then(Value::as_array)
            .ok_or("Collision metadata half_extents must be a 3-value array")?;
        if center.len() != 3 || half.len() != 3 {
            return Err(format!(
                "Collision metadata entry {index} must contain three center and half-extent values"
            ));
        }
        let rotation = entry
            .get("rotation_quaternion")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_else(|| vec![json!(1.0), json!(0.0), json!(0.0), json!(0.0)]);
        if rotation.len() != 4 {
            return Err(format!(
                "Collision metadata entry {index} rotation_quaternion must contain Blender wxyz"
            ));
        }
        let mut values = Vec::new();
        for value in center.iter().chain(half.iter()).chain(rotation.iter()) {
            let number = value
                .as_f64()
                .ok_or("Collision metadata values must be numeric")?;
            if !number.is_finite() || (values.len() >= 3 && values.len() < 6 && number <= 0.0) {
                return Err(format!(
                    "Collision metadata entry {index} contains invalid or non-positive extents"
                ));
            }
            values.push(number.to_string());
        }
        let entity_name = entry
            .get("entity")
            .and_then(Value::as_str)
            .unwrap_or("CRAI_Collider");
        command
            .arg("--collider")
            .arg(entity_name)
            .arg(values.join(","));
    }
    command
        .current_dir(root)
        .env("CARGO_TERM_COLOR", "never")
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file))
        .kill_on_drop(true);
    let (mut child, job_guard) =
        spawn_sandboxed_async(command, "Launch Bevy physics entity check").await?;
    let started = tokio::time::Instant::now();
    let mut cancelled = false;
    let mut timed_out = false;
    let status = loop {
        if started.elapsed() >= Duration::from_secs(300) {
            timed_out = true;
            windows_job::terminate(job_guard.as_ref());
            terminate_worker_leader(&mut child);
            break child
                .wait()
                .await
                .map_err(|error| format!("Wait for timed-out physics check: {error}"))?;
        }
        let completed = tokio::select! {
            result = child.wait() => Some(result),
            _ = sleep(Duration::from_secs(2)) => None,
        };
        if let Some(result) = completed {
            let status = result.map_err(|error| format!("Wait for Bevy physics check: {error}"))?;
            windows_job::terminate(job_guard.as_ref());
            terminate_worker_leader(&mut child);
            break status;
        }
        if let Ok(response) = api(
            client,
            config,
            &format!("/api/asset-agent/jobs/{}/cancel-status", job.id),
        )
        .send()
        .await
        {
            if response.status().is_success() {
                if let Ok(state) = response.json::<Value>().await {
                    if state.get("cancelled").and_then(Value::as_bool) == Some(true) {
                        cancelled = true;
                        windows_job::terminate(job_guard.as_ref());
                        terminate_worker_leader(&mut child);
                        break child.wait().await.map_err(|error| {
                            format!("Wait after physics cancellation: {error}")
                        })?;
                    }
                }
            }
        }
    };
    let log = format!(
        "{}{}",
        read_tail(&stdout_path, 5000),
        read_tail(&stderr_path, 8000)
    );
    let summary = log
        .lines()
        .find(|line| line.starts_with("CRAI_BEVY_PHYSICS_ENTITIES_OK"))
        .map(str::to_string);
    let success = status.success() && summary.is_some() && !cancelled && !timed_out;
    let report = json!({
        "schema_version": 1,
        "backend": backend,
        "collision_metadata_count": collision_manifest.len(),
        "spawned_physics_entity_summary": summary,
        "success": success,
        "exit_code": status.code(),
        "cancelled": cancelled,
        "timed_out": timed_out,
        "log_tail": log,
        "error": if success { Value::Null } else { json!(if cancelled { "cancelled by user" } else if timed_out { "physics entity check timed out" } else { "Bevy physics backend failed to spawn all metadata-derived collider entities" }) }
    });
    let report_path = work.join("physics-runtime-report.json");
    fs::write(
        &report_path,
        serde_json::to_vec_pretty(&report).map_err(|error| error.to_string())?,
    )
    .map_err(|error| format!("Write physics runtime report: {error}"))?;
    if !cancelled {
        upload_artifact(
            client,
            config,
            &job.id,
            &report_path,
            "physics-runtime-report.json",
            "application/json",
        )
        .await?;
        upload_artifact(
            client,
            config,
            &job.id,
            &runtime_adapter_path,
            "bevy_asset_runtime_physics.rs",
            "text/x-rust",
        )
        .await?;
    }
    if !success {
        return Err(report["error"]
            .as_str()
            .unwrap_or("Bevy physics runtime check failed")
            .to_string());
    }
    Ok(report)
}

async fn run_bevy_reload_check(
    client: &Client,
    config: &Config,
    job: AgentJob,
) -> Result<(), String> {
    let root = PathBuf::from(
        config
            .directories
            .get(&config.asset_project_id)
            .ok_or("No local directory registered for this Asset Project")?,
    )
    .canonicalize()
    .map_err(|e| format!("Resolve project root: {e}"))?;
    let relative = job
        .parameters
        .get("asset_path")
        .and_then(Value::as_str)
        .ok_or("Bevy reload job has no asset_path")?;
    let asset = root
        .join(relative)
        .canonicalize()
        .map_err(|e| format!("Resolve GLB path: {e}"))?;
    if !asset.starts_with(&root) || !asset.is_file() {
        return Err("GLB path is missing or resolves outside the registered project".into());
    }
    let glb_validation = validate_glb_file(&asset)?;
    if let Some(expected) = job
        .parameters
        .pointer("/asset_pipeline_glb_validation/sha256")
        .and_then(Value::as_str)
    {
        if glb_validation.get("sha256").and_then(Value::as_str) != Some(expected) {
            return Err(
                "GLB content changed after Blender QA and content-addressed validation".into(),
            );
        }
    }
    let asset_metadata = fs::metadata(&asset).map_err(|e| e.to_string())?;
    if asset_metadata.len() < 12 || asset_metadata.len() > 128 * 1024 * 1024 {
        return Err("Bevy reload input GLB must be between 12 bytes and 128 MiB".into());
    }
    let mut header = [0u8; 12];
    use std::io::Read as _;
    fs::File::open(&asset)
        .and_then(|mut file| file.read_exact(&mut header))
        .map_err(|e| format!("Read GLB header: {e}"))?;
    if &header[..4] != b"glTF" || u32::from_le_bytes(header[4..8].try_into().unwrap_or([0; 4])) != 2
    {
        return Err("Bevy reload input is not a GLB 2.0 file".into());
    }

    let cargo_toml = fs::read_to_string(root.join("Cargo.toml"))
        .map_err(|e| format!("Read project Cargo.toml: {e}"))?;
    if !cargo_toml.contains("[package]") {
        return Err("Asset Project root is a Cargo workspace without a package; register the Bevy member directory for this reload check".into());
    }
    if !cargo_toml.contains("bevy") {
        return Err("Project Cargo.toml does not declare Bevy".into());
    }
    let lock_path = root.join("Cargo.lock");
    let lockfile = fs::read_to_string(&lock_path).map_err(|_| {
        "Bevy reload check requires an existing Cargo.lock; CRAI will not create or modify it"
            .to_string()
    })?;
    let bevy_version =
        locked_bevy_version(&lockfile).ok_or("Cargo.lock has no exact bevy package entry")?;
    if !lockfile.contains("name = \"bevy_gltf\"") {
        return Err(
            "Cargo.lock does not contain bevy_gltf; enable the project's glTF asset feature first"
                .into(),
        );
    }
    let quality_report = job
        .parameters
        .get("asset_pipeline_quality_report")
        .cloned()
        .unwrap_or(Value::Null);
    let required_animation_names = quality_report
        .pointer("/required_animation_clips")
        .and_then(Value::as_array)
        .map(|clips| {
            clips
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let require_animation = !required_animation_names.is_empty();
    let require_lod = quality_report.pointer("/lod_pipeline").is_some();
    let facial_morph_index = quality_report
        .pointer("/facial_animation/morph_target_indices")
        .and_then(Value::as_object)
        .and_then(|indices| {
            indices
                .values()
                .filter_map(Value::as_u64)
                .map(|value| value as usize)
                .min()
        });
    let require_facial = facial_morph_index.is_some();
    if !lockfile.contains("name = \"bevy_animation\"") {
        return Err("The Bevy reload harness uses AnimationPlayer and AnimationTransitions; Cargo.lock has no bevy_animation package".into());
    }
    if cargo_toml.contains("default-features = false")
        && (!cargo_toml.contains("bevy_gltf") || !cargo_toml.contains("bevy_animation"))
    {
        return Err("Bevy default features are disabled; explicitly enable both bevy_gltf and bevy_animation for the reload harness".into());
    }
    if require_facial
        && cargo_toml.contains("default-features = false")
        && !cargo_toml.contains("morph")
    {
        return Err("Facial runtime verification requires Bevy morph-target support; enable the morph feature in the project's Bevy dependency".into());
    }

    let work = safe_job_dir(&root, &job.id)?;
    let suffix = Uuid::new_v4().simple().to_string();
    let example_name = format!("crai_asset_reload_check_{suffix}");
    let examples_dir = root.join("examples");
    fs::create_dir_all(&examples_dir).map_err(|e| format!("Create examples directory: {e}"))?;
    let example_path = examples_dir.join(format!("{example_name}.rs"));
    let runtime_module_name = format!("crai_asset_runtime_{suffix}.rs");
    let animation_module_name = format!("crai_animation_controller_{suffix}.rs");
    let facial_module_name = format!("crai_facial_runtime_{suffix}.rs");
    let runtime_module_path = examples_dir.join(&runtime_module_name);
    let animation_module_path = examples_dir.join(&animation_module_name);
    let facial_module_path = examples_dir.join(&facial_module_name);
    let asset_directory = root
        .join("assets")
        .join(format!("crai_asset_check_{suffix}"));
    fs::create_dir_all(&asset_directory)
        .map_err(|e| format!("Create unique Bevy asset directory: {e}"))?;
    let asset_copy = asset_directory.join("asset.glb");
    let asset_relative = format!("crai_asset_check_{suffix}/asset.glb");
    let _temporary = BevyReloadTempFiles {
        example: example_path.clone(),
        runtime_module: runtime_module_path.clone(),
        animation_module: animation_module_path.clone(),
        facial_module: facial_module_path.clone(),
        asset_copy: asset_copy.clone(),
        asset_directory: asset_directory.clone(),
    };
    fs::copy(&asset, &asset_copy)
        .map_err(|e| format!("Copy GLB into temporary Bevy asset directory: {e}"))?;
    let mut example_source = include_str!("../scripts/bevy_asset_reload_check.rs")
        .replace(
            "mod crai_asset_runtime;",
            &format!("#[path = \"{runtime_module_name}\"] mod crai_asset_runtime;"),
        )
        .replace(
            "mod crai_animation_controller;",
            &format!("#[path = \"{animation_module_name}\"] mod crai_animation_controller;"),
        );
    if require_facial {
        let morph_index =
            facial_morph_index.expect("require_facial is derived from a valid morph-target index");
        example_source = example_source
            .replace("// CRAI_FACIAL_MODULE", &format!("#[path = \"{facial_module_name}\"] mod crai_facial_runtime;"))
            .replace("// CRAI_FACIAL_PLUGIN", ".add_plugins(crai_facial_runtime::CraiFacialRuntimePlugin)")
            .replace("// CRAI_FACIAL_PROBE_RESOURCE", &format!(".insert_resource(crai_facial_runtime::CraiFacialProbeRequest::new({morph_index}))"));
        fs::write(
            &facial_module_path,
            include_str!("../scripts/bevy_facial_runtime.rs"),
        )
        .map_err(|e| format!("Write temporary Bevy facial runtime module: {e}"))?;
    } else {
        example_source = example_source.replace("// CRAI_FACIAL_MODULE", "");
        example_source = example_source.replace("// CRAI_FACIAL_PLUGIN", "");
        example_source = example_source.replace("// CRAI_FACIAL_PROBE_RESOURCE", "");
    }
    example_source = example_source
        .replace("// CRAI_FACIAL_VERIFY_SCENE", "")
        .replace("// CRAI_FACIAL_VERIFY_FUNCTION", "")
        .replace("// CRAI_FACIAL_VERIFY_SYSTEM", "");
    fs::write(&example_path, example_source)
        .map_err(|e| format!("Write temporary Bevy reload example: {e}"))?;
    fs::write(
        &runtime_module_path,
        include_str!("../scripts/bevy_asset_runtime.rs"),
    )
    .map_err(|e| format!("Write temporary Bevy LOD runtime module: {e}"))?;
    fs::write(
        &animation_module_path,
        include_str!("../scripts/bevy_animation_controller.rs"),
    )
    .map_err(|e| format!("Write temporary Bevy animation controller module: {e}"))?;
    let facial_runtime_artifact_path = work.join("bevy_facial_runtime.rs");
    if require_facial {
        fs::write(
            &facial_runtime_artifact_path,
            include_str!("../scripts/bevy_facial_runtime.rs"),
        )
        .map_err(|e| format!("Write Bevy facial runtime artifact: {e}"))?;
    }
    let runtime_artifact_path = work.join("bevy_asset_runtime.rs");
    fs::write(
        &runtime_artifact_path,
        include_str!("../scripts/bevy_asset_runtime.rs"),
    )
    .map_err(|e| format!("Write Bevy LOD runtime artifact: {e}"))?;

    let stdout_path = work.join("bevy-reload.stdout.log");
    let stderr_path = work.join("bevy-reload.stderr.log");
    let stdout_file = File::create(&stdout_path).map_err(|e| e.to_string())?;
    let stderr_file = File::create(&stderr_path).map_err(|e| e.to_string())?;
    let mut command = AsyncCommand::new("cargo");
    command
        .arg("run")
        .arg("--locked")
        .arg("--quiet")
        .arg("--example")
        .arg(example_name.as_str())
        .arg("--")
        .arg(asset_relative.as_str());
    if require_animation {
        command.arg("--require-animation");
        command
            .arg("--required-clips")
            .arg(required_animation_names.join(","));
    }
    if require_lod {
        command.arg("--require-lod");
    }
    if let Some(index) = facial_morph_index {
        command
            .arg("--require-facial")
            .arg("--facial-morph-index")
            .arg(index.to_string());
    }
    command
        .current_dir(&root)
        .env("CARGO_TERM_COLOR", "never")
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file))
        .kill_on_drop(true);
    let (mut child, job_guard) =
        spawn_sandboxed_async(command, "Launch approved Bevy reload check").await?;
    let started = tokio::time::Instant::now();
    let mut cancelled = false;
    let mut timed_out = false;
    let status = loop {
        if started.elapsed() >= Duration::from_secs(900) {
            timed_out = true;
            windows_job::terminate(job_guard.as_ref());
            terminate_worker_leader(&mut child);
            break child
                .wait()
                .await
                .map_err(|e| format!("Wait for timed-out Cargo process: {e}"))?;
        }
        let completed = tokio::select! {
            result = child.wait() => Some(result),
            _ = sleep(Duration::from_secs(2)) => None,
        };
        if let Some(result) = completed {
            let status = result.map_err(|e| format!("Wait for Cargo: {e}"))?;
            windows_job::terminate(job_guard.as_ref());
            terminate_worker_leader(&mut child);
            break status;
        }
        let response = api(
            client,
            config,
            &format!("/api/asset-agent/jobs/{}/cancel-status", job.id),
        )
        .send()
        .await;
        if let Ok(response) = response {
            if response.status().is_success() {
                if let Ok(state) = response.json::<Value>().await {
                    if state.get("cancelled").and_then(Value::as_bool) == Some(true) {
                        cancelled = true;
                        windows_job::terminate(job_guard.as_ref());
                        terminate_worker_leader(&mut child);
                        break child
                            .wait()
                            .await
                            .map_err(|e| format!("Wait after Cargo cancellation: {e}"))?;
                    }
                }
            }
        }
    };
    let log = format!(
        "{}{}",
        read_tail(&stdout_path, 6000),
        read_tail(&stderr_path, 10000)
    );
    let scene_spawn_summary = log
        .lines()
        .find(|line| line.starts_with("CRAI_BEVY_SCENE_SPAWN_OK"))
        .map(str::to_string);
    let animation_playback_summary = log
        .lines()
        .find(|line| line.starts_with("CRAI_BEVY_ANIMATION_STATE_MACHINE_OK"))
        .map(str::to_string);
    let lod_runtime_summary = log
        .lines()
        .find(|line| line.starts_with("CRAI_BEVY_LOD_RUNTIME_OK"))
        .map(str::to_string);
    let facial_runtime_summary = log
        .lines()
        .find(|line| line.starts_with("CRAI_BEVY_FACIAL_RUNTIME_OK"))
        .map(str::to_string);
    let facial_runtime_verified = !require_facial || facial_runtime_summary.is_some();
    let runtime_check_summary = if require_animation {
        animation_playback_summary.clone()
    } else if require_lod {
        lod_runtime_summary.clone()
    } else {
        scene_spawn_summary.clone()
    };
    let collision_manifest = quality_report
        .pointer("/collision_manifest")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut physics_runtime_report = None;
    let mut physics_error = None;
    if !collision_manifest.is_empty() && !cancelled && !timed_out {
        let explicit_backend = job
            .parameters
            .get("physics_backend")
            .and_then(Value::as_str);
        let physics_backend = match explicit_backend {
            Some("rapier")
                if cargo_toml.contains("bevy_rapier3d")
                    && lockfile.contains("name = \"bevy_rapier3d\"") =>
            {
                Some("rapier")
            }
            Some("avian")
                if cargo_toml.contains("avian3d") && lockfile.contains("name = \"avian3d\"") =>
            {
                Some("avian")
            }
            Some("rapier" | "avian") => None,
            Some(other) => {
                physics_error = Some(format!("Unsupported physics_backend selection: {other}"));
                None
            }
            None => detect_physics_backend(&cargo_toml, &lockfile),
        };
        if let Some(backend) = physics_backend {
            match run_bevy_physics_check(
                client,
                config,
                &job,
                &root,
                &work,
                backend,
                &collision_manifest,
            )
            .await
            {
                Ok(report) => physics_runtime_report = Some(report),
                Err(error) => physics_error = Some(error),
            }
        } else if physics_error.is_none() {
            physics_error = Some("Collision metadata exists, but the Bevy project must declare exactly one supported 3D physics backend (bevy_rapier3d or avian3d), or select physics_backend explicitly when both are installed".into());
        }
    }
    let physics_success = physics_error.is_none();
    let success = status.success()
        && runtime_check_summary.is_some()
        && facial_runtime_verified
        && physics_success
        && !cancelled
        && !timed_out;
    let error = if cancelled {
        Some("Bevy scene runtime check cancelled by user".to_string())
    } else if timed_out {
        Some("Bevy scene runtime check exceeded the 15-minute timeout".to_string())
    } else if let Some(physics_error) = physics_error.clone() {
        Some(physics_error)
    } else if !success && require_facial && !facial_runtime_verified {
        Some("Bevy loaded the GLB but the facial morph weight did not respond to the CRAI runtime controller".to_string())
    } else if !success && require_animation {
        Some("Cargo run failed or Bevy AnimationTransitions did not complete the required animation state sequence".to_string())
    } else if !success && require_lod {
        Some("Cargo run failed or the imported Bevy LOD groups did not switch visibility at the configured distances".to_string())
    } else if !success {
        Some("Cargo run failed or Bevy could not load and spawn the GLB scene with its recursive dependencies".to_string())
    } else {
        None
    };
    let report_path = work.join("bevy-reload-report.json");
    let blender_version = job
        .parameters
        .get("asset_pipeline_blender_version")
        .cloned()
        .unwrap_or(Value::Null);
    let blender_work = safe_job_dir(&root, &job.id)?;
    let blender_log = format!(
        "{}{}",
        read_tail(&blender_work.join("blender.stdout.log"), 4000),
        read_tail(&blender_work.join("blender.stderr.log"), 6000)
    );
    let mut command_description =
        format!("cargo run --locked --quiet --example {example_name} -- {asset_relative}");
    if require_animation {
        command_description.push_str(&format!(
            " --require-animation --required-clips {}",
            required_animation_names.join(",")
        ));
    }
    if require_lod {
        command_description.push_str(" --require-lod");
    }
    if let Some(index) = facial_morph_index {
        command_description.push_str(&format!(" --require-facial --facial-morph-index {index}"));
    }
    let report = json!({
        "schema_version": 3,
        "job_id": job.id.clone(),
        "asset_path": relative,
        "blender_version": blender_version.clone(),
        "quality_report": quality_report.clone(),
        "require_animation": require_animation,
        "required_animation_names": required_animation_names,
        "require_lod": require_lod,
        "require_facial": require_facial,
        "facial_runtime_summary": facial_runtime_summary,
        "facial_runtime_verified": facial_runtime_verified,
        "physics_runtime": physics_runtime_report.clone(),
        "physics_error": physics_error,
        "glb_validation": glb_validation.clone(),
        "blender_log_tail": blender_log,
        "bevy_version": bevy_version.clone(),
        "command": command_description,
        "scene_spawn_summary": scene_spawn_summary,
        "animation_playback_summary": animation_playback_summary,
        "lod_runtime_summary": lod_runtime_summary,
        "physics_runtime_summary": physics_runtime_report.as_ref().and_then(|value| value.get("spawned_physics_entity_summary")).cloned(),
        "runtime_check_summary": runtime_check_summary,
        "success": success,
        "exit_code": status.code(),
        "timed_out": timed_out,
        "cancelled": cancelled,
        "log_tail": log.clone(),
        "error": error.clone()
    });
    fs::write(
        &report_path,
        serde_json::to_vec_pretty(&report).map_err(|e| e.to_string())?,
    )
    .map_err(|e| format!("Write Bevy reload report: {e}"))?;
    if !cancelled {
        upload_artifact(
            client,
            config,
            &job.id,
            &report_path,
            "bevy-reload-report.json",
            "application/json",
        )
        .await?;
        upload_artifact(
            client,
            config,
            &job.id,
            &runtime_artifact_path,
            "bevy_asset_runtime.rs",
            "text/x-rust",
        )
        .await?;
        if require_facial {
            upload_artifact(
                client,
                config,
                &job.id,
                &facial_runtime_artifact_path,
                "bevy_facial_runtime.rs",
                "text/x-rust",
            )
            .await?;
        }
    }
    let relative_report = report_path
        .strip_prefix(&root)
        .ok()
        .map(|path| path.to_string_lossy().replace('\\', "/"));
    let mut output_files = vec![relative.to_string()];
    for filename in [
        "asset.blend",
        "preview.png",
        "quality-report.json",
        "glb-validation.json",
        "lod-manifest.json",
        "bevy_asset_runtime.rs",
        "bevy_animation_controller.rs",
        "bevy_facial_runtime.rs",
        "asset_quality_metrics.py",
        "physics-runtime-report.json",
        "bevy_asset_runtime_physics.rs",
    ] {
        let path = blender_work.join(filename);
        if path.is_file() {
            if let Ok(relative_path) = path.strip_prefix(&root) {
                output_files.push(relative_path.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    if let Some(path) = relative_report {
        output_files.push(path);
    }
    post_json(
        client,
        config,
        &format!("/api/asset-agent/jobs/{}/result", job.id),
        json!({
            "success": success,
            "output_files": if cancelled { Vec::<String>::new() } else { output_files },
            "quality_report": quality_report,
            "glb_validation": glb_validation,
            "blender_version": blender_version,
            "bevy_version": bevy_version,
            "asset_path": relative,
            "verification_report": report,
            "timed_out": timed_out,
            "cancelled": cancelled,
            "exit_code": status.code(),
            "log_tail": log,
            "error": error
        }),
    )
    .await?;
    Ok(())
}

fn validated_pipeline_blender_job_type(parameters: &Value) -> Result<&str, String> {
    let kind = parameters
        .get("blender_job_type")
        .and_then(Value::as_str)
        .unwrap_or("static_prop");
    if matches!(
        kind,
        "static_prop"
            | "humanoid_character"
            | "image_to_3d"
            | "modular_environment"
            | "animation_authoring"
            | "rig_retargeting"
            | "facial_animation"
            | "texture_atlas"
            | "material_builder"
            | "lod_generation"
    ) {
        Ok(kind)
    } else {
        Err("asset_pipeline_e2e blender_job_type must be static_prop, humanoid_character, image_to_3d, modular_environment, animation_authoring, rig_retargeting, facial_animation, texture_atlas, material_builder, or lod_generation".into())
    }
}

fn is_toolchain_job_type(job_type: &str) -> bool {
    matches!(
        job_type,
        "cargo_test"
            | "cargo_build"
            | "cargo_run"
            | "game_e2e"
            | "npm_build"
            | "npm_lint"
            | "npm_test"
            | "python_test"
    )
}

async fn report_asset_pipeline_failure(
    client: &Client,
    config: &Config,
    job: &AgentJob,
    project_root: &Path,
    error: String,
) -> Result<(), String> {
    let work = safe_job_dir(project_root, &job.id)?;
    let read_report = |name: &str| {
        fs::read(work.join(name))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
    };
    let quality_report = read_report("quality-report.json");
    let glb_validation = read_report("glb-validation.json");
    let verification_report = read_report("bevy-reload-report.json");
    let mut log_tail = read_tail(&work.join("blender.stdout.log"), 6000);
    log_tail.push_str(&read_tail(&work.join("blender.stderr.log"), 6000));
    log_tail.push_str(&read_tail(&work.join("bevy-reload.stdout.log"), 4000));
    log_tail.push_str(&read_tail(&work.join("bevy-reload.stderr.log"), 6000));
    let output_files = [
        "asset.glb",
        "preview.png",
        "quality-report.json",
        "glb-validation.json",
        "bevy-reload-report.json",
        "physics-runtime-report.json",
        "lod-manifest.json",
        "basecolor.png",
        "roughness.png",
        "metallic.png",
        "normal.png",
        "bevy_asset_runtime.rs",
        "bevy_asset_runtime_physics.rs",
        "bevy_animation_controller.rs",
    ]
    .into_iter()
    .filter(|name| work.join(name).is_file())
    .map(|name| format!(".crai/jobs/{}/{}", job.id, name))
    .collect::<Vec<_>>();
    let bevy_version = fs::read_to_string(project_root.join("Cargo.lock"))
        .ok()
        .and_then(|lockfile| locked_bevy_version(&lockfile));
    post_json(
        client,
        config,
        &format!("/api/asset-agent/jobs/{}/result", job.id),
        json!({
            "success":false,
            "output_files":output_files,
            "blender_version":blender_version(),
            "bevy_version":bevy_version,
            "asset_path":format!(".crai/jobs/{}/asset.glb",job.id),
            "quality_report":quality_report,
            "glb_validation":glb_validation,
            "verification_report":verification_report,
            "timed_out":error.to_lowercase().contains("timeout"),
            "cancelled":error.to_lowercase().contains("cancelled"),
            "exit_code":Value::Null,
            "log_tail":log_tail.chars().take(12000).collect::<String>(),
            "error":error
        }),
    )
    .await?;
    Ok(())
}

async fn run_image_generation_job(
    client: &Client,
    config: &Config,
    job: AgentJob,
) -> Result<(), String> {
    let root = config
        .directories
        .get(&config.asset_project_id)
        .ok_or("No local directory registered for this Asset Project")?;
    let root = PathBuf::from(root)
        .canonicalize()
        .map_err(|error| format!("Resolve Asset Project root: {error}"))?;
    let work = safe_job_dir(&root, &job.id)?;
    let image_path = work.join("generated-image.png");
    let report_path = work.join("image-generation-report.json");
    for path in [&image_path, &report_path] {
        if path.exists() {
            fs::remove_file(path).map_err(|error| format!("Remove stale image output: {error}"))?;
        }
    }
    let provider = env::var("CRAI_IMAGE_PROVIDER_URL")
        .map_err(|_| "CRAI_IMAGE_PROVIDER_URL is not configured".to_string())?;
    let provider = provider.trim().trim_end_matches('/');
    let token = env::var("CRAI_IMAGE_PROVIDER_TOKEN")
        .map_err(|_| "CRAI_IMAGE_PROVIDER_TOKEN is not configured".to_string())?;
    if token.len() < 32 || token.len() > 256 {
        return Err("CRAI_IMAGE_PROVIDER_TOKEN must contain 32-256 characters".into());
    }
    let expected_model =
        env::var("CRAI_IMAGE_PROVIDER_MODEL").unwrap_or_else(|_| "comfyui-workflow".to_string());
    let image_kind = job
        .parameters
        .get("image_kind")
        .and_then(Value::as_str)
        .unwrap_or("concept_art");
    if !matches!(
        image_kind,
        "concept_art"
            | "texture_base_color"
            | "texture_normal"
            | "texture_roughness"
            | "texture_metallic"
            | "texture_ao"
    ) {
        return Err("Unsupported image_kind".into());
    }
    let resolution = job
        .parameters
        .get("resolution")
        .and_then(Value::as_u64)
        .unwrap_or(1024);
    if !matches!(resolution, 512 | 768 | 1024) {
        return Err("Image resolution must be 512, 768, or 1024".into());
    }
    let seed = job
        .parameters
        .get("seed")
        .and_then(Value::as_u64)
        .unwrap_or_else(|| {
            let digest = Sha256::digest(job.id.as_bytes());
            u64::from_le_bytes(digest[..8].try_into().expect("SHA-256 prefix")) & i64::MAX as u64
        });
    let negative_prompt = job
        .parameters
        .get("negative_prompt")
        .and_then(Value::as_str)
        .unwrap_or("");
    if negative_prompt.len() > 4000 {
        return Err("negative_prompt exceeds 4 KiB".into());
    }
    let health = client
        .get(format!("{provider}/health"))
        .header("X-CRAI-Provider-Token", &token)
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|error| format!("Image provider health request failed: {error}"))?;
    if !health.status().is_success() {
        return Err(format!(
            "Image provider health check failed: HTTP {}",
            health.status()
        ));
    }
    let health_data = health
        .json::<Value>()
        .await
        .map_err(|error| format!("Invalid image provider health response: {error}"))?;
    if health_data.get("ready").and_then(Value::as_bool) != Some(true)
        || health_data.get("model").and_then(Value::as_str) != Some(expected_model.as_str())
    {
        return Err("Image provider is not ready or model identity does not match".into());
    }
    let expected_workflow_sha = health_data
        .get("workflow_sha256")
        .and_then(Value::as_str)
        .unwrap_or("");
    if expected_workflow_sha.len() != 64
        || !expected_workflow_sha
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(
            "Image provider health response has no valid workflow SHA-256 fingerprint".into(),
        );
    }
    let request = client
        .post(format!("{provider}/generate"))
        .header("X-CRAI-Provider-Token", &token)
        .header("X-CRAI-Request-Id", &job.id)
        .json(&json!({
            "request_id": job.id,
            "prompt": job.brief,
            "negative_prompt": negative_prompt,
            "image_kind": image_kind,
            "resolution": resolution,
            "seed": seed
        }))
        .timeout(Duration::from_secs(900));
    let mut send_future = Box::pin(request.send());
    let response = loop {
        tokio::select! {
            result = &mut send_future => break result.map_err(|error| format!("Image generation request failed: {error}"))?,
            _ = sleep(Duration::from_secs(2)) => {
                let cancel_response = api(client, config, &format!("/api/asset-agent/jobs/{}/cancel-status", job.id)).send().await;
                if let Ok(cancel_response) = cancel_response {
                    if cancel_response.status().is_success() {
                        if let Ok(state) = cancel_response.json::<Value>().await {
                            if state.get("cancelled").and_then(Value::as_bool) == Some(true) {
                                return Err("Image generation cancelled by user".into());
                            }
                        }
                    }
                }
            }
        }
    };
    if !response.status().is_success() {
        let status = response.status();
        let detail = response.text().await.unwrap_or_default();
        return Err(format!(
            "Image provider rejected generation (HTTP {status}): {}",
            detail.chars().take(1000).collect::<String>()
        ));
    }
    let returned_model = response
        .headers()
        .get("X-CRAI-Model")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_string();
    if returned_model != expected_model {
        return Err("Image provider output model identity is missing or mismatched".into());
    }
    let returned_seed = response
        .headers()
        .get("X-CRAI-Seed")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(seed);
    let returned_workflow_sha = response
        .headers()
        .get("X-CRAI-Workflow-SHA256")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_string();
    if returned_workflow_sha.as_str() != expected_workflow_sha {
        return Err("Image provider workflow changed between health check and generation".into());
    }
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    if !content_type.starts_with("image/png") {
        return Err(format!(
            "Image provider returned unsupported content type: {content_type}"
        ));
    }
    if response
        .content_length()
        .is_some_and(|length| length > 128 * 1024 * 1024)
    {
        return Err("Generated image exceeds the 128 MiB output limit".into());
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|error| format!("Read generated image: {error}"))?;
    if bytes.len() < 24 || bytes.len() > 128 * 1024 * 1024 || &bytes[..8] != b"\x89PNG\r\n\x1a\n" {
        return Err("Image provider output is not a bounded PNG".into());
    }
    let width = u32::from_be_bytes(bytes[16..20].try_into().map_err(|_| "Invalid PNG width")?);
    let height = u32::from_be_bytes(bytes[20..24].try_into().map_err(|_| "Invalid PNG height")?);
    if width != resolution as u32 || height != resolution as u32 {
        return Err(format!("Generated PNG dimensions {width}x{height} do not match requested resolution {resolution}"));
    }
    if width == 0 || height == 0 || width > 4096 || height > 4096 {
        return Err("Generated PNG dimensions are outside the supported range".into());
    }
    fs::write(&image_path, &bytes).map_err(|error| format!("Write generated image: {error}"))?;
    let report = json!({
        "schema_version": 1, "kind": "image_generation", "job_id": job.id,
        "image_kind": image_kind, "provider_model": returned_model, "seed": returned_seed,
        "width": width, "height": height, "content_type": "image/png", "size_bytes": bytes.len(),
        "sha256": hex::encode(Sha256::digest(&bytes)), "workflow_sha256": returned_workflow_sha,
        "prompt": job.brief,
        "negative_prompt": negative_prompt,
        "limitations": [
            "Generated texture maps are image outputs, not proof of physically correct PBR values.",
            "UV alignment, color-space interpretation, seamless tiling, and material binding require downstream Material Intelligence QA."
        ]
    });
    fs::write(
        &report_path,
        serde_json::to_vec_pretty(&report).map_err(|error| error.to_string())?,
    )
    .map_err(|error| format!("Write image-generation report: {error}"))?;
    upload_artifact(
        client,
        config,
        &job.id,
        &image_path,
        "generated-image.png",
        "image/png",
    )
    .await?;
    upload_artifact(
        client,
        config,
        &job.id,
        &report_path,
        "image-generation-report.json",
        "application/json",
    )
    .await?;
    let image_relative = image_path
        .strip_prefix(&root)
        .map_err(|error| error.to_string())?
        .to_string_lossy()
        .replace('\\', "/");
    let report_relative = report_path
        .strip_prefix(&root)
        .map_err(|error| error.to_string())?
        .to_string_lossy()
        .replace('\\', "/");
    post_json(client, config, &format!("/api/asset-agent/jobs/{}/result", job.id), json!({
        "success": true, "output_files": [image_relative, report_relative],
        "blender_version": Value::Null, "quality_report": Value::Null,
        "verification_report": {
            "kind": "image_generation", "passed": true, "image_kind": image_kind,
            "model": returned_model, "seed": returned_seed, "width": width, "height": height,
            "sha256": hex::encode(Sha256::digest(&bytes)),
            "workflow_sha256": returned_workflow_sha
        },
        "exit_code": 0,
        "log_tail": format!("Generated {image_kind} PNG ({width}x{height}) with {returned_model}, seed {returned_seed}."),
        "error": Value::Null
    })).await?;
    Ok(())
}

async fn run_job(client: &Client, config: &Config, job: AgentJob) -> Result<(), String> {
    run_job_internal(client, config, job, true).await
}

async fn run_job_internal(
    client: &Client,
    config: &Config,
    job: AgentJob,
    report_result: bool,
) -> Result<(), String> {
    if job.job_type == "asset_pipeline_e2e" {
        let blender_job_type = validated_pipeline_blender_job_type(&job.parameters)?;
        let mut blender_job = job.clone();
        blender_job.job_type = blender_job_type.to_string();
        if let Err(stage_error) =
            Box::pin(run_job_internal(client, config, blender_job, false)).await
        {
            let project_root = PathBuf::from(
                config
                    .directories
                    .get(&config.asset_project_id)
                    .ok_or("No local directory registered for this Asset Project")?,
            )
            .canonicalize()
            .map_err(|error| format!("Resolve Asset Project root: {error}"))?;
            return report_asset_pipeline_failure(client, config, &job, &project_root, stage_error)
                .await;
        }
        let project_root = PathBuf::from(
            config
                .directories
                .get(&config.asset_project_id)
                .ok_or("No local directory registered for this Asset Project")?,
        )
        .canonicalize()
        .map_err(|error| format!("Resolve Asset Project root: {error}"))?;
        let blender_work = safe_job_dir(&project_root, &job.id)?;
        let quality_report = fs::read(blender_work.join("quality-report.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
        if quality_report
            .as_ref()
            .and_then(|report| report.get("passed"))
            .and_then(Value::as_bool)
            != Some(true)
        {
            return report_asset_pipeline_failure(
                client,config,&job,&project_root,
                "Blender stage quality report is missing or did not pass; Bevy verification was not started".into()
            ).await;
        }
        let glb_validation = fs::read(blender_work.join("glb-validation.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
        if glb_validation
            .as_ref()
            .and_then(|report| report.get("valid"))
            .and_then(Value::as_bool)
            != Some(true)
        {
            return report_asset_pipeline_failure(
                client,config,&job,&project_root,
                "Independent GLB container validation is missing or did not pass; Bevy verification was not started".into()
            ).await;
        }
        let quality_report = quality_report.expect("positive quality report was checked");
        let glb_validation = glb_validation.expect("positive GLB validation report was checked");
        let mut bevy_job = job.clone();
        bevy_job.job_type = "bevy_reload_check".into();
        bevy_job.parameters["asset_path"] = json!(format!(".crai/jobs/{}/asset.glb", job.id));
        bevy_job.parameters["asset_pipeline_blender_version"] = json!(blender_version());
        bevy_job.parameters["asset_pipeline_quality_report"] = quality_report.clone();
        bevy_job.parameters["asset_pipeline_glb_validation"] = glb_validation.clone();
        if let Err(verification_error) = run_bevy_reload_check(client, config, bevy_job).await {
            return report_asset_pipeline_failure(
                client,
                config,
                &job,
                &project_root,
                verification_error,
            )
            .await;
        }
        return Ok(());
    }
    if job.job_type == "image_generation" {
        return run_image_generation_job(client, config, job).await;
    }
    if job.job_type == "blender_interactive_review" {
        let root = config
            .directories
            .get(&config.asset_project_id)
            .ok_or("No local directory registered for this Asset Project")?;
        let root = PathBuf::from(root)
            .canonicalize()
            .map_err(|error| format!("Resolve Asset Project root: {error}"))?;
        let source_job_id = job
            .parameters
            .get("source_job_id")
            .and_then(Value::as_str)
            .ok_or("Interactive review requires source_job_id")?;
        let source_work = safe_job_dir(&root, source_job_id)?;
        let blend_file = source_work
            .join("asset.blend")
            .canonicalize()
            .map_err(|error| format!("Resolve source Blender file: {error}"))?;
        if !blend_file.starts_with(&source_work) || !blend_file.is_file() {
            return Err("Source .blend file is missing or outside its job directory".into());
        }
        let blender = config
            .blender_exe
            .as_ref()
            .map(PathBuf::from)
            .filter(|path| path.is_file())
            .or_else(find_blender)
            .ok_or("Blender executable not found. Install Blender or set BLENDER_EXE.")?;
        let mut command = Command::new(&blender);
        command
            .arg(&blend_file)
            .current_dir(&root)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let (mut child, job_guard) =
            spawn_sandboxed_std(command, "Launch interactive Blender review")?;
        tokio::time::sleep(Duration::from_millis(750)).await;
        if let Some(status) = child
            .try_wait()
            .map_err(|error| format!("Check interactive Blender process: {error}"))?
        {
            return Err(format!(
                "Blender exited before the interactive review session became available (exit: {status})"
            ));
        }
        windows_job::preserve_process(job_guard)
            .map_err(|error| format!("Preserve interactive Blender resource limits: {error}"))?;
        post_json(
            client,
            config,
            &format!("/api/asset-agent/jobs/{}/result", job.id),
            json!({
                "success": true,
                "output_files": [],
                "interactive_review": true,
                "source_job_id": source_job_id,
                "blender_executable": blender.to_string_lossy(),
                "process_id": child.id(),
                "message": "Blender was launched with the selected .blend file in the local interactive desktop session.",
                "verification_report": {
                    "kind": "interactive_blender_review",
                    "source_job_id": source_job_id,
                    "process_id": child.id(),
                    "launched": true,
                    "interactive_desktop_required": true
                }
            }),
        ).await?;
        return Ok(());
    }
    if job.job_type == "bevy_reload_check" {
        return run_bevy_reload_check(client, config, job).await;
    }
    if is_toolchain_job_type(&job.job_type) {
        return run_toolchain_project_job(client, config, job).await;
    }
    if !matches!(
        job.job_type.as_str(),
        "static_prop"
            | "humanoid_character"
            | "image_to_3d"
            | "modular_environment"
            | "animation_authoring"
            | "rig_retargeting"
            | "facial_animation"
            | "texture_atlas"
            | "material_builder"
            | "lod_generation"
    ) {
        return Err(format!("Unsupported job type: {}", job.job_type));
    }
    let root = config
        .directories
        .get(&config.asset_project_id)
        .ok_or("No local directory registered. Request directory registration in CRAI first.")?;
    let root = PathBuf::from(root)
        .canonicalize()
        .map_err(|error| format!("Resolve Asset Project root: {error}"))?;
    let work = safe_job_dir(&root, &job.id)?;
    // A retried job must not inherit successful artifacts from an earlier attempt.
    for filename in [
        "asset.glb",
        "asset.blend",
        "preview.png",
        "quality-report.json",
        "vision-report.json",
        "glb-validation.json",
        "lod-manifest.json",
        "basecolor.png",
        "roughness.png",
        "metallic.png",
        "normal.png",
        "bevy_asset_runtime.rs",
        "bevy_animation_controller.rs",
    ] {
        let stale = work.join(filename);
        if stale.exists() {
            fs::remove_file(&stale)
                .map_err(|error| format!("Remove stale asset artifact {filename}: {error}"))?;
        }
    }
    let blender = config
        .blender_exe
        .as_ref()
        .map(PathBuf::from)
        .filter(|p| p.is_file())
        .or_else(find_blender)
        .ok_or("Blender executable not found. Install Blender or set BLENDER_EXE.")?
        .canonicalize()
        .map_err(|error| format!("Resolve Blender executable: {error}"))?;
    let output_glb = work.join("asset.glb");
    if job.job_type == "image_to_3d" {
        generate_image_to_3d(client, config, &job, &root, &output_glb).await?;
    }
    let (script_name, script_source) = match job.job_type.as_str() {
        "static_prop" => (
            "create_static_prop.py",
            include_str!("../scripts/create_static_prop.py"),
        ),
        "humanoid_character" => (
            "create_humanoid_character.py",
            include_str!("../scripts/create_humanoid_character.py"),
        ),
        "image_to_3d" => (
            "create_image_to_3d.py",
            include_str!("../scripts/create_image_to_3d.py"),
        ),
        "modular_environment" => (
            "create_modular_environment.py",
            include_str!("../scripts/create_modular_environment.py"),
        ),
        "animation_authoring" => (
            "create_animation_job.py",
            include_str!("../scripts/create_animation_job.py"),
        ),
        "rig_retargeting" => (
            "create_rig_retargeting.py",
            include_str!("../scripts/create_rig_retargeting.py"),
        ),
        "facial_animation" => (
            "create_facial_animation.py",
            include_str!("../scripts/create_facial_animation.py"),
        ),
        "texture_atlas" => (
            "create_texture_atlas.py",
            include_str!("../scripts/create_texture_atlas.py"),
        ),
        "material_builder" => (
            "create_material_builder.py",
            include_str!("../scripts/create_material_builder.py"),
        ),
        "lod_generation" => (
            "create_lod_pipeline.py",
            include_str!("../scripts/create_lod_pipeline.py"),
        ),
        _ => return Err("Unsupported job type".into()),
    };
    let script = work.join(script_name);
    fs::write(&script, script_source)
        .map_err(|e| format!("Write embedded reviewed Blender script: {e}"))?;
    if job.job_type == "animation_authoring" {
        fs::write(
            work.join("create_humanoid_character.py"),
            include_str!("../scripts/create_humanoid_character.py"),
        )
        .map_err(|e| format!("Write embedded humanoid animation helper: {e}"))?;
    }
    if matches!(
        job.job_type.as_str(),
        "humanoid_character" | "animation_authoring" | "rig_retargeting" | "facial_animation"
    ) {
        fs::write(
            work.join("bevy_animation_controller.rs"),
            include_str!("../scripts/bevy_animation_controller.rs"),
        )
        .map_err(|e| format!("Write embedded Bevy animation controller: {e}"))?;
    }
    if job.job_type == "facial_animation" {
        fs::write(
            work.join("bevy_facial_runtime.rs"),
            include_str!("../scripts/bevy_facial_runtime.rs"),
        )
        .map_err(|e| format!("Write embedded Bevy facial runtime module: {e}"))?;
    }
    if job.job_type == "lod_generation" {
        fs::write(
            work.join("bevy_asset_runtime.rs"),
            include_str!("../scripts/bevy_asset_runtime.rs"),
        )
        .map_err(|e| format!("Write embedded Bevy LOD runtime module: {e}"))?;
    }
    fs::write(
        work.join("asset_qa.py"),
        include_str!("../scripts/asset_qa.py"),
    )
    .map_err(|e| format!("Write embedded Asset QA module: {e}"))?;
    fs::write(
        work.join("asset_quality_metrics.py"),
        include_str!("../scripts/asset_quality_metrics.py"),
    )
    .map_err(|e| format!("Write embedded Asset Quality Metrics module: {e}"))?;
    fs::write(
        work.join("asset_geometry_budget.py"),
        include_str!("../scripts/asset_geometry_budget.py"),
    )
    .map_err(|e| format!("Write embedded Asset Geometry Budget module: {e}"))?;
    let manifest = work.join("manifest.json");
    let output_blend = work.join("asset.blend");
    let output_preview = work.join("preview.png");
    let output_qa = work.join("quality-report.json");
    let payload = json!({"job_id":job.id,"title":job.title,"brief":job.brief,"parameters":job.parameters,"output_blend":output_blend,"output_glb":output_glb,"output_preview":output_preview,"output_qa":output_qa,"asset_project_root":root,"engineering_policy":{"graphics":GRAPHICS_ENGINEERING_POLICY}});
    fs::write(
        &manifest,
        serde_json::to_vec_pretty(&payload).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    let stdout_path = work.join("blender.stdout.log");
    let stderr_path = work.join("blender.stderr.log");
    let stdout_file = File::create(&stdout_path).map_err(|e| e.to_string())?;
    let stderr_file = File::create(&stderr_path).map_err(|e| e.to_string())?;
    let strict_appcontainer = env::var("CRAI_ASSET_SANDBOX_MODE")
        .map(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "required" | "strict"
            )
        })
        .unwrap_or(false);
    let blender_directory = blender
        .parent()
        .ok_or("Blender executable has no parent directory")?
        .canonicalize()
        .map_err(|error| format!("Resolve Blender installation directory: {error}"))?;
    let mut sandbox_read_paths = vec![root.clone(), blender_directory.clone()];
    let app_data = dirs::config_dir()
        .filter(|path| path.is_dir())
        .map(|path| {
            path.canonicalize().map_err(|error| {
                format!("Resolve current-user Blender configuration root: {error}")
            })
        })
        .transpose()?;
    let mut inherited_blender_paths = Vec::new();
    if strict_appcontainer {
        let default_blender_user_root = app_data
            .as_ref()
            .map(|path| path.join("Blender Foundation").join("Blender"));
        if let Some(path) = default_blender_user_root
            .as_ref()
            .filter(|path| path.is_dir())
        {
            sandbox_read_paths.push(
                path.canonicalize().map_err(|error| {
                    format!("Resolve Blender user extension directory: {error}")
                })?,
            );
        }
        let user_blender_root = default_blender_user_root
            .as_ref()
            .and_then(|path| path.canonicalize().ok());
        for (variable, user_path) in [
            ("BLENDER_USER_CONFIG", true),
            ("BLENDER_USER_SCRIPTS", true),
            ("BLENDER_USER_DATAFILES", true),
            ("BLENDER_SYSTEM_SCRIPTS", false),
            ("BLENDER_SYSTEM_DATAFILES", false),
        ] {
            if let Some(value) = env::var_os(variable) {
                let path = PathBuf::from(value)
                    .canonicalize()
                    .map_err(|error| format!("Resolve {variable}: {error}"))?;
                let allowed_root = if user_path {
                    user_blender_root.as_ref().unwrap_or(&root)
                } else {
                    &blender_directory
                };
                if !path.starts_with(allowed_root) {
                    return Err(format!(
                        "{variable} must be beneath the approved Blender extension root {}",
                        allowed_root.display()
                    ));
                }
                sandbox_read_paths.push(path.clone());
                inherited_blender_paths.push((variable, path));
            }
        }
    }
    sandbox_read_paths.sort();
    sandbox_read_paths.dedup();
    let sandbox_read_paths = env::join_paths(sandbox_read_paths)
        .map_err(|error| format!("Build validated Blender sandbox read grants: {error}"))?;
    let (mut child, job_guard) = if strict_appcontainer {
        #[cfg(windows)]
        {
            let supervisor = appcontainer_supervisor_script_path()?;
            let powershell = powershell_executable()?;
            let profile_name = format!("CRAI.AssetAgent.Worker.{}", Uuid::new_v4().simple());
            let worker_arguments = serde_json::to_string(&vec![
                "--background",
                "--python",
                script.to_string_lossy().as_ref(),
                "--",
                "--manifest",
                manifest.to_string_lossy().as_ref(),
            ])
            .map_err(|error| format!("Serialize AppContainer worker arguments: {error}"))?;
            let mut command = AsyncCommand::new(powershell);
            command
                .args([
                    "-NoLogo",
                    "-NoProfile",
                    "-NonInteractive",
                    "-ExecutionPolicy",
                    "Bypass",
                    "-File",
                ])
                .arg(&supervisor)
                .arg("-WorkerPath")
                .arg(&blender)
                .arg("-WorkingDirectory")
                .arg(&work)
                .arg("-WorkspacePath")
                .arg(&work)
                .arg("-ProfileName")
                .arg(profile_name)
                .arg("-ArgumentsJson")
                .arg(worker_arguments)
                .arg("-TimeoutSeconds")
                .arg("900")
                .env("CRAI_ASSET_MANIFEST", &manifest)
                .env("CRAI_ASSET_SANDBOX_READ_PATHS", &sandbox_read_paths)
                .env_remove("BLENDER_USER_CONFIG")
                .env_remove("BLENDER_USER_SCRIPTS")
                .env_remove("BLENDER_USER_DATAFILES")
                .env_remove("BLENDER_SYSTEM_SCRIPTS")
                .env_remove("BLENDER_SYSTEM_DATAFILES")
                .env(
                    "PATH",
                    format!(
                        "{};{}",
                        env::var("WINDIR").unwrap_or_default() + r"\System32",
                        blender_directory.display()
                    ),
                );
            if let Some(app_data) = app_data.as_ref() {
                command.env("APPDATA", app_data);
            } else {
                command.env_remove("APPDATA");
            }
            command
                .envs(
                    inherited_blender_paths
                        .iter()
                        .map(|(key, value)| (*key, value)),
                )
                .current_dir(&work)
                .stdin(Stdio::null())
                .stdout(Stdio::from(stdout_file))
                .stderr(Stdio::from(stderr_file))
                .kill_on_drop(true);
            spawn_sandboxed_supervisor_async(command, "Launch AppContainer Blender worker").await?
        }
        #[cfg(not(windows))]
        {
            return Err("CRAI_ASSET_SANDBOX_MODE=required is supported only by the Windows AppContainer supervisor".into());
        }
    } else {
        let mut command = AsyncCommand::new(&blender);
        // Load the dedicated Windows account's enabled Blender extensions, including
        // the glTF exporter and MPFB for humanoid jobs.
        command
            .arg("--background")
            .arg("--python")
            .arg(&script)
            .arg("--")
            .arg("--manifest")
            .arg(&manifest)
            .env("CRAI_ASSET_MANIFEST", &manifest)
            .env("CRAI_ASSET_SANDBOX_READ_PATHS", &sandbox_read_paths)
            .current_dir(&work)
            .stdout(Stdio::from(stdout_file))
            .stderr(Stdio::from(stderr_file))
            .kill_on_drop(true);
        spawn_sandboxed_async(command, "Launch Blender").await?
    };
    let mut cancelled = false;
    let monitored = timeout(Duration::from_secs(900), async {
        loop {
            let completed = tokio::select! {
                result=child.wait()=>Some(result),
                _=sleep(Duration::from_secs(2))=>None,
            };
            if let Some(result) = completed {
                break result.map_err(|e| format!("Wait for Blender: {e}"));
            }
            let status_response = api(
                client,
                config,
                &format!("/api/asset-agent/jobs/{}/cancel-status", job.id),
            )
            .send()
            .await;
            if let Ok(response) = status_response {
                if response.status().is_success() {
                    if let Ok(state) = response.json::<Value>().await {
                        if state.get("cancelled").and_then(Value::as_bool) == Some(true) {
                            cancelled = true;
                            windows_job::terminate(job_guard.as_ref());
                            let _ = child.kill().await;
                            break child
                                .wait()
                                .await
                                .map_err(|e| format!("Wait after Blender cancellation: {e}"));
                        }
                    }
                }
            }
        }
    })
    .await;
    let status_result = match monitored {
        Ok(result) => result,
        Err(_) => {
            windows_job::terminate(job_guard.as_ref());
            let _ = child.kill().await;
            let _ = child.wait().await;
            if strict_appcontainer {
                recover_appcontainer_acl_journal().map_err(|error| {
                    format!("Blender timed out and AppContainer ACL recovery failed: {error}")
                })?;
            }
            return Err("Blender job exceeded the 15-minute execution timeout".into());
        }
    };
    let status = match status_result {
        Ok(status) => status,
        Err(error) => {
            if strict_appcontainer {
                windows_job::terminate(job_guard.as_ref());
                let _ = child.kill().await;
                let _ = child.wait().await;
                recover_appcontainer_acl_journal().map_err(|recovery| {
                    format!("Blender wait failed ({error}) and AppContainer ACL recovery failed: {recovery}")
                })?;
            }
            return Err(error);
        }
    };
    if strict_appcontainer {
        // The supervisor may have exited unexpectedly while a descendant was
        // still attached to the outer Job Object. Terminate the whole job before
        // attempting to remove the AppContainer SID and profile.
        windows_job::terminate(job_guard.as_ref());
        recover_appcontainer_acl_journal().map_err(|error| {
            format!("Blender worker exited but AppContainer ACL recovery failed: {error}")
        })?;
    }
    let mut log = read_tail(&stdout_path, 6000);
    log.push_str(&read_tail(&stderr_path, 6000));
    let blender_success = status.success()
        && output_blend.is_file()
        && output_glb.is_file()
        && output_preview.is_file()
        && output_qa.is_file();
    let glb_validation = if blender_success {
        let validation = validate_glb_file(&output_glb)?;
        let validation = store_content_addressed_glb(&root, &work, &output_glb, &validation)?;
        let report_path = work.join("glb-validation.json");
        fs::write(
            &report_path,
            serde_json::to_vec_pretty(&validation).map_err(|error| error.to_string())?,
        )
        .map_err(|error| format!("Write GLB validation report: {error}"))?;
        Some((validation, report_path))
    } else {
        None
    };
    let mut artifact_error = None;
    if blender_success {
        let mut artifacts: Vec<(PathBuf, &str, &str)> = vec![
            (output_glb.clone(), "asset.glb", "model/gltf-binary"),
            (
                output_blend.clone(),
                "asset.blend",
                "application/octet-stream",
            ),
            (output_preview.clone(), "preview.png", "image/png"),
            (output_qa.clone(), "quality-report.json", "application/json"),
        ];
        for (filename, content_type) in [
            ("lod-manifest.json", "application/json"),
            ("basecolor.png", "image/png"),
            ("roughness.png", "image/png"),
            ("metallic.png", "image/png"),
            ("normal.png", "image/png"),
            ("bevy_asset_runtime.rs", "text/x-rust"),
            ("bevy_animation_controller.rs", "text/x-rust"),
        ] {
            let path = work.join(filename);
            if path.is_file() {
                artifacts.push((path, filename, content_type));
            }
        }
        if let Some((_, path)) = glb_validation.as_ref() {
            artifacts.push((path.clone(), "glb-validation.json", "application/json"));
        }
        for (path, name, content_type) in artifacts {
            if let Err(error) =
                upload_artifact(client, config, &job.id, &path, name, content_type).await
            {
                artifact_error = Some(error);
                break;
            }
        }
    }
    let success = blender_success && artifact_error.is_none() && !cancelled;
    let rel_blend = output_blend
        .is_file()
        .then(|| {
            output_blend
                .strip_prefix(&root)
                .ok()
                .map(|p| p.to_string_lossy().replace('\\', "/"))
        })
        .flatten();
    let rel_glb = output_glb
        .is_file()
        .then(|| {
            output_glb
                .strip_prefix(&root)
                .ok()
                .map(|p| p.to_string_lossy().replace('\\', "/"))
        })
        .flatten();
    let rel_qa = output_qa
        .is_file()
        .then(|| {
            output_qa
                .strip_prefix(&root)
                .ok()
                .map(|p| p.to_string_lossy().replace('\\', "/"))
        })
        .flatten();
    let rel_glb_validation = glb_validation.as_ref().and_then(|(_, path)| {
        path.strip_prefix(&root)
            .ok()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
    });
    let quality_report = fs::read(&output_qa)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
    let glb_validation_report = glb_validation
        .as_ref()
        .map(|(report, _)| report.clone())
        .unwrap_or(Value::Null);
    if report_result {
        post_json(client,config,&format!("/api/asset-agent/jobs/{}/result",job.id),json!({
            "success":success,"output_files":([rel_blend,rel_glb,rel_qa,rel_glb_validation].into_iter().flatten().collect::<Vec<_>>()),
            "blender_version":blender_version(),"quality_report":quality_report,
            "glb_validation":glb_validation_report,"exit_code":status.code(),
            "log_tail":log.chars().rev().take(12000).collect::<String>().chars().rev().collect::<String>(),
            "error":if success{Value::Null}else{json!(if cancelled{"cancelled by user".to_string()}else{artifact_error.unwrap_or_else(||"Blender failed or expected output files were not created".to_string())})}
        })).await?;
    } else if !success {
        return Err(if cancelled {
            "Blender stage of asset_pipeline_e2e was cancelled".into()
        } else {
            artifact_error.unwrap_or_else(|| {
                "Blender stage of asset_pipeline_e2e failed QA or artifact upload".into()
            })
        });
    }
    if success {
        println!(
            "Asset job {} completed. GLB: {}",
            job.id,
            output_glb.display()
        );
    } else {
        eprintln!("Asset job {} failed. Logs: {}", job.id, work.display());
    }
    Ok(())
}
async fn run() -> Result<(), String> {
    let mut config = load_config()?;
    let control_client = Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| format!("Build Asset Agent control client: {e}"))?;
    let job_client = Client::builder()
        .timeout(Duration::from_secs(300))
        .build()
        .map_err(|e| format!("Build Asset Agent job-transfer client: {e}"))?;
    println!(
        "CRAI Local Asset Agent {} | device {}",
        AGENT_VERSION, config.device_id
    );
    loop {
        match api_post(&control_client, &config, "/api/asset-agent/heartbeat")
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => {}
            Ok(r) if is_authentication_failure(r.status()) => return Err(format!("Asset Agent credentials were rejected by the backend (HTTP {}). Revoke/re-pair this workstation before retrying.", r.status())),
            Ok(r) => eprintln!("Heartbeat rejected: HTTP {}", r.status()),
            Err(e) => eprintln!("Heartbeat failed: {e}"),
        }
        match api(&control_client, &config, "/api/asset-agent/commands/next")
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => {
                if let Ok(envelope) = r.json::<CommandEnvelope>().await {
                    if let Some(command) = envelope.command {
                        let command_id = command.id.clone();
                        let command_claim_epoch = command.claim_epoch;
                        if let Err(e) = handle_command(&control_client, &mut config, command).await {
                            eprintln!("Directory command failed: {e}");
                            let _ = post_json(
                                &control_client,
                                &config,
                                &format!("/api/asset-agent/commands/{command_id}/complete"),
                                json!({"claim_epoch":command_claim_epoch,"success":false,"error":e}),
                            )
                            .await;
                        }
                    }
                }
            }
            Ok(r) if is_authentication_failure(r.status()) => return Err(format!("Asset Agent command polling was denied (HTTP {}). The paired credential may be revoked or unauthorized; re-pair this workstation.", r.status())),
            Ok(r) => eprintln!("Command poll rejected: HTTP {}", r.status()),
            Err(e) => eprintln!("Command poll failed: {e}"),
        }
        match api(&control_client, &config, "/api/asset-agent/jobs/next")
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => {
                if let Ok(envelope) = r.json::<JobEnvelope>().await {
                    if let Some(job) = envelope.job {
                        let job_id = job.id.clone();
                        // Job execution can exceed the Backend's 30-minute stale-lease
                        // window. Keep the lease alive independently of the worker future.
                        let heartbeat_client = control_client.clone();
                        let heartbeat_config = config.clone();
                        let heartbeat_job_id = job_id.clone();
                        let mut heartbeat = tokio::spawn(async move {
                            let mut consecutive_failures = 0;
                            let heartbeat_path =
                                format!("/api/asset-agent/jobs/{heartbeat_job_id}/heartbeat");
                            loop {
                                sleep(Duration::from_secs(60)).await;
                                match api_post(
                                    &heartbeat_client,
                                    &heartbeat_config,
                                    &heartbeat_path,
                                )
                                .send()
                                .await
                                {
                                    Ok(response) if response.status().is_success() => {
                                        consecutive_failures = 0;
                                    }
                                    Ok(response) => {
                                        let status = response.status();
                                        consecutive_failures += 1;
                                        if active_job_heartbeat_failure_requires_termination(
                                            Some(status),
                                            consecutive_failures,
                                        ) {
                                            return Err(format!(
                                                "Active-job heartbeat could not renew its lease after {consecutive_failures} consecutive failures (HTTP {status}); terminating the active job."
                                            ));
                                        }
                                        eprintln!(
                                            "Active-job heartbeat rejected: HTTP {status} (consecutive failures: {consecutive_failures}/{ACTIVE_JOB_HEARTBEAT_FAILURE_LIMIT})"
                                        );
                                    }
                                    Err(error) => {
                                        consecutive_failures += 1;
                                        if active_job_heartbeat_failure_requires_termination(
                                            None,
                                            consecutive_failures,
                                        ) {
                                            return Err(format!(
                                                "Active-job heartbeat could not renew its lease after {consecutive_failures} consecutive network failures; terminating the active job: {error}"
                                            ));
                                        }
                                        eprintln!(
                                            "Active-job heartbeat failed: {error} (consecutive failures: {consecutive_failures}/{ACTIVE_JOB_HEARTBEAT_FAILURE_LIMIT})"
                                        );
                                    }
                                }
                            }
                        });
                        let mut job_future = Box::pin(run_job(&job_client, &config, job));
                        let job_result = tokio::select! {
                            result = &mut job_future => result,
                            heartbeat_result = &mut heartbeat => {
                                match heartbeat_result {
                                    Ok(Err(error)) => Err(error),
                                    Ok(Ok(())) => Err("Active-job heartbeat stopped unexpectedly".into()),
                                    Err(error) => Err(format!("Active-job heartbeat task failed: {error}")),
                                }
                            }
                        };
                        // Dropping the active job future drops its owned Windows
                        // JobGuard. The kill-on-close Job Object then terminates the
                        // complete child process tree after credential revocation.
                        drop(job_future);
                        heartbeat.abort();
                        if let Err(e) = job_result {
                            eprintln!("Asset job error: {e}");
                            let _=post_json(&job_client,&config,&format!("/api/asset-agent/jobs/{job_id}/result"),json!({
                            "success":false,"output_files":[],"blender_version":blender_version(),
                            "exit_code":null,"log_tail":"","error":e
                        })).await;
                        }
                    }
                }
            }
            Ok(r) if is_authentication_failure(r.status()) => return Err(format!("Asset Agent job polling was denied (HTTP {}). The paired credential may be revoked or unauthorized; re-pair this workstation.", r.status())),
            Ok(r) => eprintln!("Job poll rejected: HTTP {}", r.status()),
            Err(e) => eprintln!("Job poll failed: {e}"),
        }
        sleep(Duration::from_secs(5)).await;
    }
}
struct CollectorInstanceLock(*mut std::ffi::c_void);

impl Drop for CollectorInstanceLock {
    fn drop(&mut self) {
        #[link(name = "Kernel32")]
        unsafe extern "system" {
            fn CloseHandle(handle: *mut std::ffi::c_void) -> i32;
        }
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn acquire_collector_instance_lock() -> Result<CollectorInstanceLock, String> {
    use std::ptr;
    #[link(name = "Kernel32")]
    unsafe extern "system" {
        fn CreateMutexW(
            attributes: *mut std::ffi::c_void,
            initial_owner: i32,
            name: *const u16,
        ) -> *mut std::ffi::c_void;
        fn GetLastError() -> u32;
        fn CloseHandle(handle: *mut std::ffi::c_void) -> i32;
    }
    const ERROR_ALREADY_EXISTS: u32 = 183;
    let name: Vec<u16> = "Local\\CRAI.AssetAgent.Collector.v1"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let handle = unsafe { CreateMutexW(ptr::null_mut(), 0, name.as_ptr()) };
    if handle.is_null() {
        return Err(format!(
            "Asset Agent single-instance mutex failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        unsafe {
            let _ = CloseHandle(handle);
        }
        return Err(
            "CRAI Asset Agent Collector is already running for this Windows session".into(),
        );
    }
    Ok(CollectorInstanceLock(handle))
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = env::args().collect();
    let _collector_instance = if args.get(1).map(String::as_str) == Some("run") {
        match acquire_collector_instance_lock() {
            Ok(lock) => Some(lock),
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
    } else {
        None
    };
    if let Err(error) = recover_appcontainer_acl_journal() {
        eprintln!("{error}");
        std::process::exit(1);
    }
    let result = match args.get(1).map(String::as_str) {
        Some("pair") => match args.get(2) {
            Some(url) => pair(url).await,
            None => Err("Usage: crai-asset-agent pair <https://crai-host>".into()),
        },
        Some("run") => run().await,
        Some("status") => match load_config() {
            Ok(c) => {
                println!(
                    "Paired device {} for project {} at {}",
                    c.device_id, c.asset_project_id, c.backend_url
                );
                Ok(())
            }
            Err(e) => Err(e),
        },
        _ => Err("Usage: crai-asset-agent pair <backend-url> | run | status".into()),
    };
    if let Err(error) = result {
        eprintln!("{error}");
        std::process::exit(1);
    }
}

#[cfg(all(test, windows))]
mod windows_dpapi_tests {
    #[test]
    fn current_user_dpapi_round_trip_protects_agent_credentials() {
        let plaintext = br#"{"token":"test-secret-token","device_id":"device-test"}"#;
        let ciphertext = super::windows_dpapi::protect(plaintext)
            .expect("CryptProtectData should protect credentials for the current user");
        assert_ne!(ciphertext.as_slice(), plaintext);
        let restored = super::windows_dpapi::unprotect(&ciphertext)
            .expect("CryptUnprotectData should restore credentials for the same user");
        assert_eq!(restored.as_slice(), plaintext);
    }

    #[test]
    fn dpapi_ciphertext_cannot_be_parsed_as_plaintext_json() {
        let plaintext = br#"{"token":"test-secret-token"}"#;
        let ciphertext = super::windows_dpapi::protect(plaintext).unwrap();
        assert!(serde_json::from_slice::<serde_json::Value>(&ciphertext).is_err());
    }
}

#[cfg(all(test, windows))]
#[test]
fn protected_config_migration_atomically_replaces_an_existing_file() {
    use std::fs;
    let root = std::env::temp_dir().join(format!("crai-dpapi-replace-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&root).unwrap();
    let temporary = root.join("asset-agent.tmp");
    let destination = root.join("asset-agent.json");
    fs::write(&temporary, b"new-protected-config").unwrap();
    fs::write(&destination, b"legacy-plaintext-config").unwrap();

    publish_config_file(&temporary, &destination).unwrap();

    assert_eq!(fs::read(&destination).unwrap(), b"new-protected-config");
    assert!(!temporary.exists());
    fs::remove_dir_all(root).unwrap();
}

#[cfg(test)]
mod agent_authentication_tests {
    #[test]
    fn active_job_lease_heartbeat_terminates_after_consecutive_failures() {
        use reqwest::StatusCode;

        assert!(super::active_job_heartbeat_failure_requires_termination(
            Some(StatusCode::UNAUTHORIZED),
            1
        ));
        assert!(super::active_job_heartbeat_failure_requires_termination(
            Some(StatusCode::FORBIDDEN),
            1
        ));
        assert!(!super::active_job_heartbeat_failure_requires_termination(
            Some(StatusCode::SERVICE_UNAVAILABLE),
            1
        ));
        assert!(!super::active_job_heartbeat_failure_requires_termination(
            None, 2
        ));
        assert!(super::active_job_heartbeat_failure_requires_termination(
            None, 3
        ));
        assert!(super::active_job_heartbeat_failure_requires_termination(
            Some(StatusCode::SERVICE_UNAVAILABLE),
            3
        ));
    }

    #[test]
    fn agent_heartbeat_requests_use_the_backend_post_contract() {
        use reqwest::Method;
        use std::collections::HashMap;

        let config = super::Config {
            backend_url: "http://127.0.0.1:8000".into(),
            device_id: "device".into(),
            asset_project_id: "project".into(),
            token: "secret-token".into(),
            blender_exe: None,
            directories: HashMap::new(),
        };
        let request = super::api_post(
            &reqwest::Client::new(),
            &config,
            "/api/asset-agent/heartbeat",
        )
        .build()
        .unwrap();
        assert_eq!(request.method(), Method::POST);
        assert_eq!(
            request.headers().get("x-crai-agent-token").unwrap(),
            "secret-token"
        );
    }

    #[test]
    fn revoked_or_unauthorized_agent_credentials_are_terminal() {
        assert!(super::is_authentication_failure(
            reqwest::StatusCode::UNAUTHORIZED
        ));
        assert!(super::is_authentication_failure(
            reqwest::StatusCode::FORBIDDEN
        ));
        assert!(!super::is_authentication_failure(
            reqwest::StatusCode::SERVICE_UNAVAILABLE
        ));
        assert!(!super::is_authentication_failure(
            reqwest::StatusCode::TOO_MANY_REQUESTS
        ));
    }
}

#[cfg(test)]
mod toolchain_policy_tests {
    use super::{
        collect_game_e2e_harnesses, data_uri_payload_length, is_toolchain_job_type,
        store_content_addressed_glb, validate_glb_bytes, validate_glb_file,
    };
    use uuid::Uuid;

    #[test]
    fn game_e2e_harness_requires_startup_scene_input_and_interaction_tests() {
        let root = std::env::temp_dir().join(format!("crai-game-e2e-{}", uuid::Uuid::new_v4()));
        let tests = root.join("crates").join("game").join("tests");
        std::fs::create_dir_all(&tests).unwrap();
        let harness = tests.join("crai_e2e.rs");
        std::fs::write(
            &harness,
            r#"
            #[test] fn crai_e2e_startup_boots_game_plugin() { let app = create_app(); assert!(app.is_running()); }
            #[test] fn crai_e2e_scene_spawn_loads_initial_scene() { let entity = world.spawn(); assert!(world.contains(entity)); }
            #[tokio::test] async fn crai_e2e_player_input_changes_state() { let input = keyboard.input(); assert!(state.changed_by(input)); }
            #[test] fn crai_e2e_gameplay_interaction_updates_world() { let interaction = world.interact(); assert!(interaction.triggered()); }
            #[tokio::test] async fn crai_e2e_multiplayer_session_connects_peers() { let session = network.connect_peer(); assert!(session.peer_connected()); }
            #[test] fn crai_e2e_network_replication_converges_state() { let replication = network.replicate_state(); assert!(replication.is_converged()); }
            #[tokio::test] async fn crai_e2e_disconnect_reconnect_restores_session() { session.disconnect(); session.reconnect(); assert!(session.is_connected()); }
            #[test] fn crai_e2e_deterministic_replay_matches_state_hash() { let replay = runner.replay(); let hash = replay.state_hash(); assert_eq!(hash, expected_hash); }
            #[test] fn crai_e2e_visual_qa_compares_scene_screenshot_pixels() { let screenshot = renderer.capture_frame(); let diff = image_diff(&screenshot, &baseline); assert!(diff.changed_pixel_ratio < 0.02); }
        "#,
        )
        .unwrap();
        let (paths, coverage) = super::validate_game_e2e_harness(&root).unwrap();
        assert_eq!(paths, vec!["crates/game/tests/crai_e2e.rs"]);
        assert_eq!(coverage.len(), 9);
        assert!(coverage.contains(&"crai_e2e_visual_qa"));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn game_e2e_harness_discovery_rejects_oversized_sources() {
        let root = std::env::temp_dir().join(format!("crai-game-e2e-oversized-{}", Uuid::new_v4()));
        let tests = root.join("crates/game/tests");
        std::fs::create_dir_all(&tests).unwrap();
        std::fs::write(tests.join("crai_e2e.rs"), vec![b' '; 1024 * 1024 + 1]).unwrap();
        let error = collect_game_e2e_harnesses(&root).unwrap_err();
        assert!(error.contains("1 MiB per-file limit"));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn game_e2e_harness_ignores_comments_strings_and_ignored_tests() {
        let fake = r##"
            // #[test] fn crai_e2e_startup_boots_game_plugin() {}
            /*
            #[tokio::test]
            async fn crai_e2e_scene_spawn_loads_initial_scene() {}
            */
            const EXAMPLE: &str = "#[test] fn crai_e2e_player_input_changes_state() {}";
            #[test]
            #[ignore]
            fn crai_e2e_gameplay_interaction_updates_world() {}
        "##;
        let found = super::required_game_e2e_test_functions(fake);
        assert!(
            found.is_empty(),
            "comments, string literals and ignored tests are not executable coverage"
        );
    }

    #[test]
    fn game_e2e_visual_qa_requires_capture_and_image_assertions() {
        let fake = r#"
            #[test]
            fn crai_e2e_visual_qa_only_checks_dimensions() {
                let screenshot = renderer.capture_frame();
                let dimensions = screenshot.dimensions();
                assert!(dimensions.width > 0 && dimensions.height > 0);
            }
        "#;
        let found = super::required_game_e2e_test_functions(fake);
        assert!(
            !found.contains("crai_e2e_visual_qa"),
            "visual QA must inspect image dimensions or pixels, not merely capture a frame"
        );
    }

    #[test]
    fn game_e2e_rejects_constant_and_self_comparison_assertions() {
        let fake = r#"
            #[test]
            fn crai_e2e_startup_only_asserts_true() { let app = create_app(); assert!(true); }
            #[test]
            fn crai_e2e_scene_spawn_compares_constants() { let entity = world.spawn(); assert_eq!(1, 1); }
            #[test]
            fn crai_e2e_player_input_compares_value_to_itself() { let input = read_input(); assert_eq!(input, input); }
        "#;
        let found = super::required_game_e2e_test_functions(fake);
        assert!(
            found.is_empty(),
            "constant and tautological assertions are not meaningful E2E evidence"
        );
    }

    #[test]
    fn game_e2e_harness_rejects_missing_runtime_coverage() {
        let root =
            std::env::temp_dir().join(format!("crai-game-e2e-incomplete-{}", uuid::Uuid::new_v4()));
        let tests = root.join("tests");
        std::fs::create_dir_all(&tests).unwrap();
        std::fs::write(
            tests.join("crai_e2e.rs"),
            "#[test] fn crai_e2e_startup_boots_game_plugin() {}",
        )
        .unwrap();
        assert!(super::validate_game_e2e_harness(&root).is_err());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn blender_bevy_pipeline_accepts_only_supported_generation_stages() {
        for kind in [
            "static_prop",
            "humanoid_character",
            "image_to_3d",
            "modular_environment",
            "animation_authoring",
            "rig_retargeting",
            "facial_animation",
            "texture_atlas",
            "lod_generation",
        ] {
            assert_eq!(
                super::validated_pipeline_blender_job_type(
                    &serde_json::json!({"blender_job_type":kind})
                )
                .unwrap(),
                kind
            );
        }
        assert_eq!(
            super::validated_pipeline_blender_job_type(&serde_json::json!({})).unwrap(),
            "static_prop"
        );
        assert!(super::validated_pipeline_blender_job_type(
            &serde_json::json!({"blender_job_type":"powershell"})
        )
        .is_err());
    }

    #[test]
    fn glb_validator_accepts_valid_v2_json_container_and_rejects_length_mismatch() {
        let json = br#"{"asset":{"version":"2.0"}}"#;
        let padding = (4 - (json.len() % 4)) % 4;
        let mut chunk = json.to_vec();
        chunk.extend(std::iter::repeat(b' ').take(padding));
        let total = 12 + 8 + chunk.len();
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"glTF");
        bytes.extend_from_slice(&2u32.to_le_bytes());
        bytes.extend_from_slice(&(total as u32).to_le_bytes());
        bytes.extend_from_slice(&(chunk.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&0x4E4F534Au32.to_le_bytes());
        bytes.extend_from_slice(&chunk);
        let report = validate_glb_bytes(&bytes).unwrap();
        assert_eq!(report["valid"], true);
        assert_eq!(report["asset_version"], "2.0");
        assert_eq!(report["byte_length"], total);
        assert_eq!(report["chunk_count"], 1);
        bytes[8..12].copy_from_slice(&((total + 4) as u32).to_le_bytes());
        assert!(validate_glb_bytes(&bytes).is_err());
    }

    #[test]
    fn glb_validator_rejects_unbundled_texture_and_dangling_material_texture() {
        fn make_glb(document: &str) -> Vec<u8> {
            let json = document.as_bytes();
            let padding = (4 - (json.len() % 4)) % 4;
            let mut chunk = json.to_vec();
            chunk.extend(std::iter::repeat(b' ').take(padding));
            let total = 12 + 8 + chunk.len();
            let mut bytes = Vec::new();
            bytes.extend_from_slice(b"glTF");
            bytes.extend_from_slice(&2u32.to_le_bytes());
            bytes.extend_from_slice(&(total as u32).to_le_bytes());
            bytes.extend_from_slice(&(chunk.len() as u32).to_le_bytes());
            bytes.extend_from_slice(&0x4E4F534Au32.to_le_bytes());
            bytes.extend_from_slice(&chunk);
            bytes
        }
        let external_image =
            make_glb(r#"{"asset":{"version":"2.0"},"images":[{"uri":"textures/albedo.png"}]}"#);
        assert!(validate_glb_bytes(&external_image)
            .unwrap_err()
            .contains("external texture URI"));
        let dangling_texture = make_glb(
            r#"{"asset":{"version":"2.0"},"materials":[{"normalTexture":{"index":2}}],"textures":[]}"#,
        );
        assert!(validate_glb_bytes(&dangling_texture)
            .unwrap_err()
            .contains("missing texture"));
    }

    #[test]
    fn glb_validator_rejects_missing_buffer_view_index_and_bad_alignment() {
        fn make_glb(document: &str) -> Vec<u8> {
            let json = document.as_bytes();
            let padding = (4 - (json.len() % 4)) % 4;
            let mut chunk = json.to_vec();
            chunk.extend(std::iter::repeat(b' ').take(padding));
            let total = 12 + 8 + chunk.len();
            let mut bytes = Vec::new();
            bytes.extend_from_slice(b"glTF");
            bytes.extend_from_slice(&2u32.to_le_bytes());
            bytes.extend_from_slice(&(total as u32).to_le_bytes());
            bytes.extend_from_slice(&(chunk.len() as u32).to_le_bytes());
            bytes.extend_from_slice(&0x4E4F534Au32.to_le_bytes());
            bytes.extend_from_slice(&chunk);
            bytes
        }

        let missing_buffer_index = make_glb(
            r#"{"asset":{"version":"2.0"},"buffers":[{"uri":"data:application/octet-stream;base64,AAAAAA==","byteLength":4}],"bufferViews":[{"byteLength":4}]}"#,
        );
        assert!(validate_glb_bytes(&missing_buffer_index)
            .unwrap_err()
            .contains("no valid buffer index"));

        let misaligned_offset = make_glb(
            r#"{"asset":{"version":"2.0"},"buffers":[{"uri":"data:application/octet-stream;base64,AAAAAAAAAAA=","byteLength":8}],"bufferViews":[{"buffer":0,"byteOffset":2,"byteLength":4}]}"#,
        );
        assert!(validate_glb_bytes(&misaligned_offset)
            .unwrap_err()
            .contains("aligned to four bytes"));
    }

    #[test]
    fn glb_validator_rejects_invalid_binary_chunk_padding() {
        fn make_glb(buffer_length: u32, padding: &[u8]) -> Vec<u8> {
            let json = format!(
                r#"{{"asset":{{"version":"2.0"}},"buffers":[{{"byteLength":{buffer_length}}}]}}"#
            );
            let json_bytes = json.as_bytes();
            let json_padding = (4 - (json_bytes.len() % 4)) % 4;
            let mut json_chunk = json_bytes.to_vec();
            json_chunk.extend(std::iter::repeat(b' ').take(json_padding));
            let mut bin_chunk = vec![0u8; buffer_length as usize];
            bin_chunk.extend_from_slice(padding);
            let total = 12 + 8 + json_chunk.len() + 8 + bin_chunk.len();
            let mut bytes = Vec::new();
            bytes.extend_from_slice(b"glTF");
            bytes.extend_from_slice(&2u32.to_le_bytes());
            bytes.extend_from_slice(&(total as u32).to_le_bytes());
            bytes.extend_from_slice(&(json_chunk.len() as u32).to_le_bytes());
            bytes.extend_from_slice(&0x4E4F534Au32.to_le_bytes());
            bytes.extend_from_slice(&json_chunk);
            bytes.extend_from_slice(&(bin_chunk.len() as u32).to_le_bytes());
            bytes.extend_from_slice(&0x004E4942u32.to_le_bytes());
            bytes.extend_from_slice(&bin_chunk);
            bytes
        }

        assert!(validate_glb_bytes(&make_glb(4, &[0, 0, 0, 0]))
            .unwrap_err()
            .contains("more than three padding bytes"));
        assert!(validate_glb_bytes(&make_glb(1, &[0, 1, 0]))
            .unwrap_err()
            .contains("padding must contain zero bytes"));
        assert!(validate_glb_bytes(&make_glb(1, &[0, 0, 0])).is_ok());
    }

    #[test]
    fn glb_validator_rejects_malformed_or_length_mismatched_data_uris() {
        fn make_glb(document: &str) -> Vec<u8> {
            let json = document.as_bytes();
            let padding = (4 - (json.len() % 4)) % 4;
            let mut chunk = json.to_vec();
            chunk.extend(std::iter::repeat(b' ').take(padding));
            let total = 12 + 8 + chunk.len();
            let mut bytes = Vec::new();
            bytes.extend_from_slice(b"glTF");
            bytes.extend_from_slice(&2u32.to_le_bytes());
            bytes.extend_from_slice(&(total as u32).to_le_bytes());
            bytes.extend_from_slice(&(chunk.len() as u32).to_le_bytes());
            bytes.extend_from_slice(&0x4E4F534Au32.to_le_bytes());
            bytes.extend_from_slice(&chunk);
            bytes
        }

        let malformed = make_glb(
            r#"{"asset":{"version":"2.0"},"buffers":[{"uri":"data:application/octet-stream;base64,@@@=","byteLength":2}]}"#,
        );
        assert!(validate_glb_bytes(&malformed)
            .unwrap_err()
            .contains("invalid characters or padding"));

        let mismatch = make_glb(
            r#"{"asset":{"version":"2.0"},"buffers":[{"uri":"data:application/octet-stream;base64,AAAAAA==","byteLength":8}]}"#,
        );
        assert!(validate_glb_bytes(&mismatch)
            .unwrap_err()
            .contains("byteLength declares 8"));
    }

    #[test]
    fn data_uri_base64_requires_canonical_padding_bits() {
        assert_eq!(
            data_uri_payload_length("data:application/octet-stream;base64,AA==").unwrap(),
            1
        );
        assert_eq!(
            data_uri_payload_length("data:application/octet-stream;base64,AAA=").unwrap(),
            2
        );
        assert!(
            data_uri_payload_length("data:application/octet-stream;base64,AB==")
                .unwrap_err()
                .contains("unused padding bits")
        );
        assert!(
            data_uri_payload_length("data:application/octet-stream;base64,AAB=")
                .unwrap_err()
                .contains("unused padding bits")
        );
    }

    #[test]
    fn glb_validator_rejects_ambiguous_image_sources() {
        let json = br#"{"asset":{"version":"2.0"},"buffers":[{"uri":"data:application/octet-stream;base64,AAAAAA==","byteLength":4}],"bufferViews":[{"buffer":0,"byteLength":4}],"images":[{"uri":"data:image/png;base64,AA==","bufferView":0,"mimeType":"image/png"}]}"#;
        let padding = (4 - (json.len() % 4)) % 4;
        let mut chunk = json.to_vec();
        chunk.extend(std::iter::repeat(b' ').take(padding));
        let total = 12 + 8 + chunk.len();
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"glTF");
        bytes.extend_from_slice(&2u32.to_le_bytes());
        bytes.extend_from_slice(&(total as u32).to_le_bytes());
        bytes.extend_from_slice(&(chunk.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&0x4E4F534Au32.to_le_bytes());
        bytes.extend_from_slice(&chunk);

        assert!(validate_glb_bytes(&bytes)
            .unwrap_err()
            .contains("exactly one of uri or bufferView"));
    }

    #[test]
    fn content_addressed_glb_store_rejects_untrusted_digest_paths() {
        let root = std::env::temp_dir().join(format!("crai-glb-invalid-digest-{}", Uuid::new_v4()));
        let work = root.join(".crai/jobs/one");
        std::fs::create_dir_all(&work).unwrap();
        let asset = work.join("asset.glb");
        std::fs::write(&asset, b"not a glb").unwrap();
        let result = store_content_addressed_glb(
            &root,
            &work,
            &asset,
            &serde_json::json!({"sha256":"../../outside"}),
        );
        assert!(result.is_err());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn concurrent_content_addressed_publication_never_exposes_partial_files() {
        let root = std::env::temp_dir().join(format!("crai-glb-race-{}", Uuid::new_v4()));
        let first_work = root.join(".crai/jobs/first");
        let second_work = root.join(".crai/jobs/second");
        std::fs::create_dir_all(&first_work).unwrap();
        std::fs::create_dir_all(&second_work).unwrap();
        let json = br#"{"asset":{"version":"2.0"}}"#;
        let padding = (4 - (json.len() % 4)) % 4;
        let mut chunk = json.to_vec();
        chunk.extend(std::iter::repeat(b' ').take(padding));
        let total = 12 + 8 + chunk.len();
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"glTF");
        bytes.extend_from_slice(&2u32.to_le_bytes());
        bytes.extend_from_slice(&(total as u32).to_le_bytes());
        bytes.extend_from_slice(&(chunk.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&0x4E4F534Au32.to_le_bytes());
        bytes.extend_from_slice(&chunk);
        let first_asset = first_work.join("asset.glb");
        let second_asset = second_work.join("asset.glb");
        std::fs::write(&first_asset, &bytes).unwrap();
        std::fs::write(&second_asset, &bytes).unwrap();
        let first_validation = validate_glb_file(&first_asset).unwrap();
        let second_validation = validate_glb_file(&second_asset).unwrap();

        let root_a = root.clone();
        let work_a = first_work.clone();
        let asset_a = first_asset.clone();
        let validation_a = first_validation.clone();
        let first = std::thread::spawn(move || {
            store_content_addressed_glb(&root_a, &work_a, &asset_a, &validation_a)
        });
        let root_b = root.clone();
        let work_b = second_work.clone();
        let asset_b = second_asset.clone();
        let second = std::thread::spawn(move || {
            store_content_addressed_glb(&root_b, &work_b, &asset_b, &second_validation)
        });
        let first_report = first.join().unwrap().unwrap();
        let second_report = second.join().unwrap().unwrap();
        assert_eq!(first_report["sha256"], second_report["sha256"]);
        let stored = root
            .join(".crai/assets/sha256")
            .join(format!("{}.glb", first_report["sha256"].as_str().unwrap()));
        let stored_validation = validate_glb_file(&stored).unwrap();
        assert_eq!(stored_validation["sha256"], first_report["sha256"]);
        assert!(validate_glb_file(&first_asset).is_ok());
        assert!(validate_glb_file(&second_asset).is_ok());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn content_addressed_glb_store_reuses_existing_digest() {
        let root = std::env::temp_dir().join(format!("crai-glb-store-{}", Uuid::new_v4()));
        let first_work = root.join(".crai/jobs/first");
        let second_work = root.join(".crai/jobs/second");
        std::fs::create_dir_all(&first_work).unwrap();
        std::fs::create_dir_all(&second_work).unwrap();
        let json = br#"{"asset":{"version":"2.0"}}"#;
        let padding = (4 - (json.len() % 4)) % 4;
        let mut chunk = json.to_vec();
        chunk.extend(std::iter::repeat(b' ').take(padding));
        let total = 12 + 8 + chunk.len();
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"glTF");
        bytes.extend_from_slice(&2u32.to_le_bytes());
        bytes.extend_from_slice(&(total as u32).to_le_bytes());
        bytes.extend_from_slice(&(chunk.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&0x4E4F534Au32.to_le_bytes());
        bytes.extend_from_slice(&chunk);
        let first_asset = first_work.join("asset.glb");
        std::fs::write(&first_asset, &bytes).unwrap();
        let first_validation = validate_glb_file(&first_asset).unwrap();
        let first_report =
            store_content_addressed_glb(&root, &first_work, &first_asset, &first_validation)
                .unwrap();
        assert_eq!(first_report["content_store_hit"], false);

        let second_asset = second_work.join("asset.glb");
        std::fs::write(&second_asset, &bytes).unwrap();
        let second_validation = validate_glb_file(&second_asset).unwrap();
        let second_report =
            store_content_addressed_glb(&root, &second_work, &second_asset, &second_validation)
                .unwrap();
        assert_eq!(second_report["content_store_hit"], true);
        assert_eq!(second_report["sha256"], first_report["sha256"]);
        assert!(validate_glb_file(&second_asset).is_ok());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn glb_validator_rejects_orphan_binary_chunk() {
        let json = br#"{"asset":{"version":"2.0"}}"#;
        let padding = (4 - (json.len() % 4)) % 4;
        let mut json_chunk = json.to_vec();
        json_chunk.extend(std::iter::repeat(b' ').take(padding));
        let bin_chunk = [0u8; 4];
        let total = 12 + 8 + json_chunk.len() + 8 + bin_chunk.len();
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"glTF");
        bytes.extend_from_slice(&2u32.to_le_bytes());
        bytes.extend_from_slice(&(total as u32).to_le_bytes());
        bytes.extend_from_slice(&(json_chunk.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&0x4E4F534Au32.to_le_bytes());
        bytes.extend_from_slice(&json_chunk);
        bytes.extend_from_slice(&(bin_chunk.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&0x004E4942u32.to_le_bytes());
        bytes.extend_from_slice(&bin_chunk);
        assert!(validate_glb_bytes(&bytes)
            .unwrap_err()
            .contains("declares no buffers"));
    }

    #[test]
    fn glb_validator_rejects_truncated_and_unaligned_chunks() {
        let mut bytes = b"glTF".to_vec();
        bytes.extend_from_slice(&2u32.to_le_bytes());
        bytes.extend_from_slice(&20u32.to_le_bytes());
        bytes.extend_from_slice(&3u32.to_le_bytes());
        bytes.extend_from_slice(&0x4E4F534Au32.to_le_bytes());
        assert!(validate_glb_bytes(&bytes).is_err());
    }

    #[test]
    fn toolchain_dispatch_is_an_explicit_allowlist() {
        for allowed in [
            "cargo_test",
            "cargo_build",
            "cargo_run",
            "game_e2e",
            "npm_build",
            "npm_lint",
            "npm_test",
            "python_test",
        ] {
            assert!(
                is_toolchain_job_type(allowed),
                "{allowed} should be allowed"
            );
        }
        for denied in [
            "shell",
            "powershell",
            "cmd",
            "npm_install",
            "python_script",
            "cargo_custom",
        ] {
            assert!(
                !is_toolchain_job_type(denied),
                "{denied} must not be accepted"
            );
        }
    }
}

#[cfg(windows)]
#[cfg(test)]
mod credential_protection_tests {
    use super::{protect_config_payload, unprotect_config_payload, CONFIG_DPAPI_MAGIC};

    #[test]
    fn dpapi_credential_envelope_round_trips_for_current_user() {
        let plaintext = br#"{"backend_url":"https://localhost","token":"test-secret"}"#;
        let ciphertext = protect_config_payload(plaintext).expect("DPAPI protect should succeed");
        assert_ne!(ciphertext, plaintext);

        let mut envelope = CONFIG_DPAPI_MAGIC.to_vec();
        envelope.extend_from_slice(&ciphertext);
        assert!(envelope.starts_with(CONFIG_DPAPI_MAGIC));
        let restored = unprotect_config_payload(&envelope[CONFIG_DPAPI_MAGIC.len()..])
            .expect("current-user DPAPI unprotect should succeed");
        assert_eq!(restored, plaintext);
    }

    #[test]
    fn dpapi_rejects_corrupted_ciphertext() {
        assert!(unprotect_config_payload(b"not-a-dpapi-blob").is_err());
    }
}

#[cfg(not(windows))]
#[cfg(test)]
mod credential_protection_platform_tests {
    use super::{protect_config_payload, unprotect_config_payload};

    #[test]
    fn credential_persistence_fails_closed_without_windows_dpapi() {
        assert!(protect_config_payload(b"secret").is_err());
        assert!(unprotect_config_payload(b"ciphertext").is_err());
    }
}

#[cfg(test)]
mod collector_instance_tests {
    use super::acquire_collector_instance_lock;

    #[test]
    fn collector_mutex_rejects_duplicates_and_releases_after_exit() {
        let first = acquire_collector_instance_lock()
            .expect("first collector must acquire the instance mutex");
        let duplicate = acquire_collector_instance_lock();
        assert!(duplicate.is_err(), "a second collector must be rejected");
        drop(first);
        assert!(
            acquire_collector_instance_lock().is_ok(),
            "the mutex must be released when the collector exits"
        );
    }
}
