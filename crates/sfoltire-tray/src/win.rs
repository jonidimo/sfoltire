//! Windows-only tray UI, process supervisor and shortcut installer.
//!
//! Everything here is compiled only for `cfg(windows)`; the pure helpers it
//! uses live in sibling modules and are tested on every OS.

use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIconBuilder};
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, SetLastError, ERROR_ALREADY_EXISTS, HANDLE, WAIT_FAILED,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MessageBoxW, MsgWaitForMultipleObjectsEx, PeekMessageW, TranslateMessage,
    MB_ICONERROR, MB_ICONINFORMATION, MB_OK, MSG, PM_REMOVE, QS_ALLINPUT, SW_SHOWNORMAL, WM_QUIT,
};

use crate::config::{load_bind_from_file, BindAddr};
use crate::health::{classify, Health, HealthReport};
use crate::icons::{badge_rgba, ICON_SIZE};
use crate::logging::{log_file, rotate_if_needed, MAX_LOG_BYTES};
use crate::managed::{
    data_dir, database_port, is_managed_pg, load_embedder_config, pg_runtime,
    resolve_embedder_paths, status_line, PgRuntime,
};
use crate::shortcuts::{
    powershell_path, shortcut_paths, uninstall_arguments, url_file_contents, wants_quiet,
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;

pub fn run() {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."));
    let bind = load_bind_from_file(&exe_dir.join(".env"));
    let appdata = appdata_dir();
    let args: Vec<String> = std::env::args().skip(1).collect();

    // `--quiet` (console installers): no MessageBox at all, so the caller
    // never blocks waiting for a mouse click. Errors go to the tray log and
    // the exit code signals failure.
    let quiet = wants_quiet(&args);
    if args.iter().any(|a| a == "--install-shortcuts") {
        match install_shortcuts(&exe_dir, &appdata, bind.port) {
            Ok(()) => {
                if !quiet {
                    info_box("Start Menu shortcuts installed.");
                }
            }
            Err(e) => {
                if quiet {
                    append_tray_log(&e);
                    std::process::exit(1);
                }
                fatal(&e);
            }
        }
        return;
    }
    if args.iter().any(|a| a == "--uninstall-shortcuts") {
        match uninstall_shortcuts(&appdata) {
            Ok(()) => {
                if !quiet {
                    info_box("Start Menu shortcuts removed.");
                }
            }
            Err(e) => {
                if quiet {
                    append_tray_log(&e);
                    std::process::exit(1);
                }
                fatal(&e);
            }
        }
        return;
    }

    let Some(_singleton) = Singleton::acquire() else {
        // Another instance owns the tray: just surface the Web UI and leave.
        open_url(&bind.web_url());
        return;
    };

    if let Err(e) = run_tray(&exe_dir, &appdata, bind) {
        fatal(&e);
    }
}

fn run_tray(exe_dir: &Path, appdata: &Path, bind: BindAddr) -> Result<(), String> {
    let paths = shortcut_paths(appdata);

    let status_item = MenuItem::new("Status: Starting…", false, None);
    let open_item = MenuItem::new("Open Web UI", true, None);
    let start_item = MenuItem::new("Start Gateway", true, None);
    let stop_item = MenuItem::new("Stop Gateway", false, None);
    let doctor_item = MenuItem::new("Run Doctor", true, None);
    let logs_item = MenuItem::new("Open Logs Folder", true, None);
    let pg_log_item = MenuItem::new("Open PostgreSQL Log", true, None);
    let env_item = MenuItem::new("Edit .env", true, None);
    let install_item = MenuItem::new("Install Start Menu Shortcuts", true, None);
    let uninstall_item = MenuItem::new("Remove Start Menu Shortcuts", true, None);
    let startup_item = CheckMenuItem::new("Start with Windows", true, paths.startup.exists(), None);
    let quit_item = MenuItem::new("Quit", true, None);

    let menu = Menu::new();
    menu.append_items(&[
        &status_item,
        &open_item,
        &start_item,
        &stop_item,
        &doctor_item,
        &logs_item,
        &pg_log_item,
        &env_item,
        &PredefinedMenuItem::separator(),
        &install_item,
        &uninstall_item,
        &startup_item,
        &PredefinedMenuItem::separator(),
        &quit_item,
    ])
    .map_err(|e| format!("build menu: {e}"))?;

    // External mode: something already answers on the port (Docker/WSL2) or the
    // sibling gateway could not be spawned.
    let external = http_get(&bind, "/health").is_some();
    let mut supervisor = Supervisor::default();
    if !external {
        if let Err(e) = supervisor.start(exe_dir) {
            append_tray_log(&e);
        }
    }
    start_item.set_enabled(!external && !supervisor.running());
    stop_item.set_enabled(!external && supervisor.running());

    let tray = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip("sfoltire")
        .with_icon(icon(Health::Amber))
        .build()
        .map_err(|e| format!("create tray icon: {e}"))?;

    let shared = Arc::new(Mutex::new(HealthReport::default()));
    spawn_health_thread(bind.clone(), Arc::clone(&shared));

    let ids = Ids {
        open: open_item.id().clone(),
        start: start_item.id().clone(),
        stop: stop_item.id().clone(),
        doctor: doctor_item.id().clone(),
        logs: logs_item.id().clone(),
        pg_log: pg_log_item.id().clone(),
        env: env_item.id().clone(),
        install: install_item.id().clone(),
        uninstall: uninstall_item.id().clone(),
        startup: startup_item.id().clone(),
        quit: quit_item.id().clone(),
    };
    let receiver = MenuEvent::receiver();
    let mut last_health: Option<Health> = None;
    let mut force_status = false;
    let mut msg: MSG = unsafe { std::mem::zeroed() };

    loop {
        unsafe {
            let wait = MsgWaitForMultipleObjectsEx(0, std::ptr::null(), 250, QS_ALLINPUT, 0);
            if wait == WAIT_FAILED {
                break;
            }
            while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                if msg.message == WM_QUIT {
                    supervisor.stop();
                    return Ok(());
                }
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        while let Ok(event) = receiver.try_recv() {
            let id = event.id();
            if id == &ids.open {
                open_url(&bind.web_url());
            } else if id == &ids.start {
                if let Err(e) = supervisor.start(exe_dir) {
                    append_tray_log(&e);
                    error_box(&e);
                }
                force_status = true;
            } else if id == &ids.stop {
                supervisor.stop();
                force_status = true;
            } else if id == &ids.doctor {
                open_doctor_terminal(exe_dir);
            } else if id == &ids.logs {
                open_path(&logs_dir());
            } else if id == &ids.pg_log {
                let log = pg_runtime(exe_dir, &data_dir(&local_appdata())).log;
                if log.exists() {
                    open_path(&log);
                } else {
                    error_box(&format!(
                        "No PostgreSQL log yet (managed PostgreSQL not started by the tray): {}",
                        log.display()
                    ));
                }
            } else if id == &ids.env {
                open_path(&exe_dir.join(".env"));
            } else if id == &ids.install {
                if let Err(e) = install_shortcuts(exe_dir, appdata, bind.port) {
                    error_box(&e);
                }
            } else if id == &ids.uninstall {
                if let Err(e) = uninstall_shortcuts(appdata) {
                    error_box(&e);
                }
            } else if id == &ids.startup {
                if startup_item.is_checked() {
                    let tray_exe = exe_dir.join("sfoltire-tray.exe");
                    if let Err(e) =
                        create_lnk(&paths.startup, &tray_exe, None, exe_dir, Some(&tray_exe))
                    {
                        error_box(&e);
                    }
                } else if paths.startup.exists() {
                    let _ = fs::remove_file(&paths.startup);
                }
            } else if id == &ids.quit {
                supervisor.stop();
                return Ok(());
            }
            start_item.set_enabled(!external && !supervisor.running());
            stop_item.set_enabled(!external && supervisor.running());
        }

        supervisor.reap();
        let running = supervisor.running();
        let want_start = !external && !running;
        let want_stop = !external && running;
        if start_item.is_enabled() != want_start {
            start_item.set_enabled(want_start);
        }
        if stop_item.is_enabled() != want_stop {
            stop_item.set_enabled(want_stop);
        }
        let report = shared.lock().map(|guard| guard.clone()).unwrap_or_default();
        if force_status || last_health != Some(report.health) {
            force_status = false;
            let _ = tray.set_icon(Some(icon(report.health)));
            let (pg_local, embed_local) =
                supervisor.managed_markers(exe_dir, &data_dir(&local_appdata()), external);
            let base = report.status_label(external, bind.port);
            let tooltip_full = report.tooltip(external, bind.port);
            let tooltip_base = tooltip_full
                .strip_prefix("sfoltire — ")
                .unwrap_or(&tooltip_full);
            let _ = tray.set_tooltip(Some(format!(
                "sfoltire — {}",
                status_line(tooltip_base, pg_local, embed_local)
            )));
            status_item.set_text(format!(
                "Status: {}",
                status_line(&base, pg_local, embed_local)
            ));
            last_health = Some(report.health);
        }
    }
    supervisor.stop();
    Ok(())
}

struct Ids {
    open: MenuId,
    start: MenuId,
    stop: MenuId,
    doctor: MenuId,
    logs: MenuId,
    pg_log: MenuId,
    env: MenuId,
    install: MenuId,
    uninstall: MenuId,
    startup: MenuId,
    quit: MenuId,
}

fn icon(health: Health) -> Icon {
    Icon::from_rgba(badge_rgba(health), ICON_SIZE, ICON_SIZE).expect("built-in icon is valid")
}

fn spawn_health_thread(bind: BindAddr, shared: Arc<Mutex<HealthReport>>) {
    std::thread::spawn(move || loop {
        let report = match http_get(&bind, "/health") {
            Some((status, body)) => classify(Some(status), &body),
            None => classify(None, ""),
        };
        if let Ok(mut guard) = shared.lock() {
            *guard = report;
        }
        std::thread::sleep(Duration::from_secs(5));
    });
}

fn http_get(bind: &BindAddr, path: &str) -> Option<(u16, String)> {
    let host = bind.probe_host();
    let addr = (host, bind.port).to_socket_addrs().ok()?.next()?;
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(800)).ok()?;
    // /health probes embedder/upstream with a bounded budget; allow margin
    // so a degraded-but-answering gateway renders Amber instead of Red.
    stream.set_read_timeout(Some(Duration::from_secs(4))).ok()?;
    stream
        .set_write_timeout(Some(Duration::from_secs(2)))
        .ok()?;
    write!(
        stream,
        "GET {path} HTTP/1.0\r\nHost: {host}\r\nConnection: close\r\n\r\n"
    )
    .ok()?;
    let mut buf = String::new();
    stream.read_to_string(&mut buf).ok()?;
    let status = buf
        .lines()
        .next()?
        .split_whitespace()
        .nth(1)?
        .parse()
        .ok()?;
    let body = buf.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
    Some((status, body))
}

// ── child process + job object ─────────────────────────────────────────────

struct Job(HANDLE);

impl Job {
    fn new() -> Option<Self> {
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return None;
            }
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                std::ptr::addr_of!(info).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            if ok == 0 {
                CloseHandle(job);
                return None;
            }
            Some(Self(job))
        }
    }

    fn assign(&self, child: &Child) -> bool {
        use std::os::windows::io::AsRawHandle;
        unsafe { AssignProcessToJobObject(self.0, child.as_raw_handle().cast()) != 0 }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        // KILL_ON_JOB_CLOSE: closing the last handle terminates the child tree.
        unsafe { CloseHandle(self.0) };
    }
}

fn port_listening(port: u16) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    TcpStream::connect_timeout(&addr, Duration::from_millis(300)).is_ok()
}

fn database_port_from_env(exe_dir: &Path) -> u16 {
    let text = fs::read_to_string(exe_dir.join(".env")).unwrap_or_default();
    database_port(&text)
}

/// Start the installer-managed portable PostgreSQL when it is installed, the
/// configured database port is free, and nothing else is already serving it.
/// Returns Ok(true) only when this call started the server (so `stop` later
/// knows it may — and must — shut exactly that server down). The server is
/// NEVER attached to a job object: it always stops via `pg_ctl stop -m fast`.
fn start_managed_pg(exe_dir: &Path, data_dir: &Path) -> Result<bool, String> {
    if !is_managed_pg(exe_dir, data_dir) {
        return Ok(false);
    }
    let port = database_port_from_env(exe_dir);
    if port_listening(port) {
        append_tray_log(&format!(
            "managed PostgreSQL port {port} already listening; not starting another"
        ));
        return Ok(false);
    }
    let runtime = pg_runtime(exe_dir, data_dir);
    if let Some(dir) = runtime.log.parent() {
        fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    }
    // No pipes: stdout/stderr are null so the detached postgres.exe daemon
    // cannot inherit an open pipe handle and block anyone waiting for EOF.
    // pg_ctl's own diagnostics land in the -l log file.
    let status = Command::new(&runtime.pg_ctl)
        .arg("start")
        .arg("-D")
        .arg(&runtime.pgdata)
        .arg("-l")
        .arg(&runtime.log)
        .arg("-w")
        .arg("-t")
        .arg("20")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .map_err(|e| format!("spawn {}: {e}", runtime.pg_ctl.display()))?;
    if status.success() {
        append_tray_log(&format!("managed PostgreSQL started on port {port}"));
        return Ok(true);
    }
    Err(format!(
        "pg_ctl start failed (exit {}): see {}",
        status.code().unwrap_or(-1),
        runtime.log.display()
    ))
}

/// Spawn the tray-managed embedder described by `<exe_dir>/embedder.json`
/// when its port is free. Assigned to its own job so tray exit takes it down;
/// failure is a warning (the gateway starts without the vector leg degraded,
/// exactly as before), never fatal.
fn start_managed_embedder(exe_dir: &Path, data_dir: &Path, job: &Job) -> Option<Child> {
    let config = load_embedder_config(exe_dir)?;
    if port_listening(config.port) {
        append_tray_log(&format!(
            "embedder port {} already listening; not starting llama-server",
            config.port
        ));
        return None;
    }
    let argv = resolve_embedder_paths(&config, exe_dir);
    let (command, args) = argv.split_first()?;
    let logs = data_dir.join("logs");
    if let Err(e) = fs::create_dir_all(&logs) {
        append_tray_log(&format!("create {}: {e}", logs.display()));
        return None;
    }
    let log_path = logs.join("embedder.log");
    let stdout = match fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
    {
        Ok(file) => file,
        Err(e) => {
            append_tray_log(&format!("open {}: {e}", log_path.display()));
            return None;
        }
    };
    let stderr = match stdout.try_clone() {
        Ok(file) => file,
        Err(e) => {
            append_tray_log(&format!("clone embedder log handle: {e}"));
            return None;
        }
    };
    match Command::new(command)
        .args(args)
        .current_dir(exe_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr))
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
    {
        Ok(child) => {
            if !job.assign(&child) {
                append_tray_log("warning: could not attach embedder to its job object");
            }
            append_tray_log(&format!("managed embedder started ({command})"));
            Some(child)
        }
        Err(e) => {
            append_tray_log(&format!(
                "warning: could not start embedder {command}: {e} (see {})",
                log_path.display()
            ));
            None
        }
    }
}

#[derive(Default)]
struct Supervisor {
    job: Option<Job>,
    child: Option<Child>,
    embed_job: Option<Job>,
    embedder: Option<Child>,
    pg_started: bool,
    pg_runtime: Option<PgRuntime>,
}

impl Supervisor {
    fn start(&mut self, exe_dir: &Path) -> Result<(), String> {
        if self.child.is_some() {
            return Ok(());
        }
        let gateway = exe_dir.join("sfoltire.exe");
        if !gateway.is_file() {
            return Err(format!(
                "sfoltire.exe not found next to the tray: {}",
                gateway.display()
            ));
        }
        let log = log_file(&local_appdata());
        if let Some(dir) = log.parent() {
            fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
        }
        let _ = rotate_if_needed(&log, MAX_LOG_BYTES);
        let stdout = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log)
            .map_err(|e| format!("open {}: {e}", log.display()))?;
        let stderr = stdout
            .try_clone()
            .map_err(|e| format!("clone log handle: {e}"))?;
        // Managed portable PostgreSQL first: the gateway must never start
        // against a database port whose server is not up yet. A start
        // failure aborts the gateway start so the caller can show the error.
        let data = data_dir(&local_appdata());
        match start_managed_pg(exe_dir, &data) {
            Ok(true) => {
                self.pg_started = true;
                self.pg_runtime = Some(pg_runtime(exe_dir, &data));
            }
            Ok(false) => {}
            Err(e) => return Err(e),
        }
        let job = Job::new();
        let child = Command::new(&gateway)
            .arg("serve")
            .current_dir(exe_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::from(stdout))
            .stderr(Stdio::from(stderr))
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("spawn {}: {e}", gateway.display()))?;
        if let Some(job) = &job {
            if !job.assign(&child) {
                append_tray_log("warning: could not attach gateway to the job object");
            }
        }
        self.job = job;
        self.child = Some(child);
        // Embedder last and best-effort: its absence only degrades search.
        let embed_job = Job::new();
        let embedder = embed_job
            .as_ref()
            .and_then(|job| start_managed_embedder(exe_dir, &data, job));
        self.embed_job = embed_job;
        self.embedder = embedder;
        Ok(())
    }

    fn stop(&mut self) {
        // Closing the job first guarantees the whole child tree dies.
        self.job = None;
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        // The embedder lives in its own job; closing it ends that tree.
        self.embed_job = None;
        if let Some(mut child) = self.embedder.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        // Only a PostgreSQL this tray session started is stopped, and only
        // cleanly via pg_ctl (never by job close / hard kill) so WAL flushes.
        if self.pg_started {
            self.pg_started = false;
            if let Some(runtime) = self.pg_runtime.take() {
                // Null stdio, no .output(): same pipe-inheritance rule as start.
                let status = Command::new(&runtime.pg_ctl)
                    .arg("stop")
                    .arg("-D")
                    .arg(&runtime.pgdata)
                    .arg("-m")
                    .arg("fast")
                    .arg("-w")
                    .arg("-t")
                    .arg("15")
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .creation_flags(CREATE_NO_WINDOW)
                    .status();
                match status {
                    Ok(st) if st.success() => {
                        append_tray_log("managed PostgreSQL stopped cleanly (pg_ctl stop -m fast)")
                    }
                    Ok(st) => append_tray_log(&format!(
                        "warning: pg_ctl stop exited {}",
                        st.code().unwrap_or(-1)
                    )),
                    Err(e) => append_tray_log(&format!("warning: pg_ctl stop failed: {e}")),
                }
            }
        }
    }

    fn reap(&mut self) {
        let exited = self
            .child
            .as_mut()
            .is_some_and(|child| matches!(child.try_wait(), Ok(Some(_))));
        if exited {
            self.child = None;
            self.job = None;
        }
        let embedder_exited = self
            .embedder
            .as_mut()
            .is_some_and(|child| matches!(child.try_wait(), Ok(Some(_))));
        if embedder_exited {
            self.embedder = None;
            self.embed_job = None;
        }
    }

    /// (pg_local, embed_local) for the status line. In external-monitor mode
    /// (Docker/WSL2 already serving :8083) neither marker is shown: the tray
    /// did not start those services, so claiming them would be dishonest.
    fn managed_markers(&self, exe_dir: &Path, data_dir: &Path, external: bool) -> (bool, bool) {
        if external {
            return (false, false);
        }
        let pg_local = self.pg_started || is_managed_pg(exe_dir, data_dir);
        let embed_local = self.embedder.is_some() || load_embedder_config(exe_dir).is_some();
        (pg_local, embed_local)
    }

    fn running(&self) -> bool {
        self.child.is_some()
    }
}

// ── single instance mutex ─────────────────────────────────────────────────

struct Singleton(HANDLE);

impl Singleton {
    fn acquire() -> Option<Self> {
        let name = wide("Local\\sfoltire-tray-singleton");
        unsafe {
            SetLastError(0);
            let handle = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
            if handle.is_null() {
                return None;
            }
            if GetLastError() == ERROR_ALREADY_EXISTS {
                CloseHandle(handle);
                return None;
            }
            Some(Self(handle))
        }
    }
}

impl Drop for Singleton {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

// ── shortcuts ─────────────────────────────────────────────────────────────

fn install_shortcuts(exe_dir: &Path, appdata: &Path, port: u16) -> Result<(), String> {
    let paths = shortcut_paths(appdata);
    fs::create_dir_all(&paths.folder)
        .map_err(|e| format!("create {}: {e}", paths.folder.display()))?;
    let tray_exe = exe_dir.join("sfoltire-tray.exe");
    create_lnk(&paths.tray, &tray_exe, None, exe_dir, Some(&tray_exe))?;
    let comspec = std::env::var_os("ComSpec")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("C:\\Windows\\System32\\cmd.exe"));
    create_lnk(
        &paths.doctor,
        &comspec,
        // No inner quotes: the file name has no spaces, the shortcut's
        // working directory is the exe dir, and pre-quoting gets
        // double-escaped by Command argument quoting on the menu path.
        Some("/K sfoltire.exe doctor"),
        exe_dir,
        Some(&tray_exe),
    )?;
    fs::write(&paths.web_ui, url_file_contents(port))
        .map_err(|e| format!("write {}: {e}", paths.web_ui.display()))?;
    // Uninstall shortcut: runs the published uninstaller in its own console
    // so users never have to locate scripts/uninstall.ps1 themselves.
    let system_root = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("C:\\Windows"));
    let powershell = powershell_path(&system_root);
    create_lnk(
        &paths.uninstall,
        &powershell,
        Some(&uninstall_arguments()),
        exe_dir,
        None,
    )?;
    Ok(())
}

fn uninstall_shortcuts(appdata: &Path) -> Result<(), String> {
    let paths = shortcut_paths(appdata);
    if paths.folder.exists() {
        fs::remove_dir_all(&paths.folder)
            .map_err(|e| format!("remove {}: {e}", paths.folder.display()))?;
    }
    if paths.startup.exists() {
        fs::remove_file(&paths.startup)
            .map_err(|e| format!("remove {}: {e}", paths.startup.display()))?;
    }
    Ok(())
}

fn create_lnk(
    lnk: &Path,
    target: &Path,
    arguments: Option<&str>,
    working_dir: &Path,
    icon_location: Option<&Path>,
) -> Result<(), String> {
    let mut link = mslnk::ShellLink::new(target)
        .map_err(|e| format!("create link for {}: {e}", target.display()))?;
    link.set_working_dir(Some(working_dir.to_string_lossy().into_owned()));
    if let Some(arguments) = arguments {
        link.set_arguments(Some(arguments.to_string()));
    }
    if let Some(icon) = icon_location {
        link.set_icon_location(Some(icon.to_string_lossy().into_owned()));
    }
    link.create_lnk(lnk)
        .map_err(|e| format!("write {}: {e}", lnk.display()))
}

// ── helpers ───────────────────────────────────────────────────────────────

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

fn appdata_dir() -> PathBuf {
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn local_appdata() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn logs_dir() -> PathBuf {
    log_file(&local_appdata())
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn append_tray_log(message: &str) {
    let dir = logs_dir();
    let _ = fs::create_dir_all(&dir);
    if let Ok(mut file) = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("sfoltire-tray.log"))
    {
        let _ = writeln!(file, "{message}");
    }
}

fn open_url(url: &str) {
    let operation = wide("open");
    let file = wide(url);
    unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            operation.as_ptr(),
            file.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        );
    }
}

fn open_path(path: &Path) {
    open_url(&path.to_string_lossy());
}

fn open_doctor_terminal(exe_dir: &Path) {
    let comspec = std::env::var_os("ComSpec")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("C:\\Windows\\System32\\cmd.exe"));
    let _ = Command::new(comspec)
        .current_dir(exe_dir)
        // Separate args, no pre-quoting: Rust's Command quoting would
        // backslash-escape embedded quotes, which cmd.exe cannot parse
        // (""sfoltire.exe" doctor" -> "not recognized"). The exe sits in
        // the working directory and its name has no spaces.
        .args(["/K", "sfoltire.exe", "doctor"])
        .creation_flags(CREATE_NEW_CONSOLE)
        .spawn();
}

fn message_box(text: &str, icon: u32) {
    let text = wide(text);
    let caption = wide("sfoltire");
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            caption.as_ptr(),
            MB_OK | icon,
        );
    }
}

fn error_box(text: &str) {
    append_tray_log(text);
    message_box(text, MB_ICONERROR);
}

fn info_box(text: &str) {
    message_box(text, MB_ICONINFORMATION);
}

fn fatal(text: &str) {
    error_box(text);
}
