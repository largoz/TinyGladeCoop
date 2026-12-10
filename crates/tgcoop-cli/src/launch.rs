//! Starting and stopping the game with the agent loaded: in an isolated testbed (tests,
//! Linux) or from the real install (`play`: actual play, Linux and Windows).
//!
//! Linux loads the agent with `LD_PRELOAD`. Windows starts the game suspended, loads the
//! agent DLL into it, runs the agent's `tgcoop_start` and only then resumes the game
//! (see `inject_windows`).

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::Serialize;
use tgcoop_core::game;

use crate::output::CliError;
use crate::testbed;

pub const AGENT_ENV: &str = "TGCOOP_AGENT";

#[derive(Serialize)]
pub struct Launched {
    pub pid: u32,
    /// Folder with the agent's log, capture, control file and the pid.
    pub run_dir: PathBuf,
    pub agent: Option<PathBuf>,
    pub log: PathBuf,
    pub capture: PathBuf,
    pub exit_code: Option<i32>,
}

/// File name of the agent library on this platform.
fn agent_file_name() -> &'static str {
    if cfg!(windows) { "tgcoop_agent.dll" } else { "libtgcoop_agent.so" }
}

/// The agent next to the `tgcoop` executable, or the one named by `TGCOOP_AGENT`.
pub fn default_agent() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os(AGENT_ENV) {
        return Some(PathBuf::from(p));
    }
    let next_to_cli = std::env::current_exe().ok()?.with_file_name(agent_file_name());
    next_to_cli.is_file().then_some(next_to_cli)
}

pub struct LaunchOptions<'a> {
    pub agent: Option<&'a Path>,
    pub no_agent: bool,
    pub wait: bool,
    pub extra_env: Vec<(String, String)>,
    pub args: Vec<String>,
}

/// How long after start-up the launcher watches the game for isolation leaks.
const VERIFY_SECS: u64 = 30;
/// The agent writes its first log line before the game's `main`; this is generous.
const AGENT_LOAD_DEADLINE_MS: u128 = 8000;

/// Why a launch was refused or the game was killed.
fn violation(code: &'static str, msg: String) -> CliError {
    CliError::new(code, msg)
}

/// Launches a testbed's game: isolated HOME, guarded against the owner's real data.
pub fn launch(dir: &Path, opts: LaunchOptions<'_>) -> Result<Launched, CliError> {
    testbed::load(dir)?;
    if cfg!(windows) {
        return Err(CliError::new(
            "unsupported",
            "testbeds are not isolated on Windows yet (the game's saves cannot be redirected); use `tgcoop play`",
        ));
    }
    let game_dir = dir.join("game");
    let install = game::inspect(&game_dir, None).map_err(|e| CliError::new("game", e.to_string()))?;
    spawn(&install, dir, Some(&dir.join("home")), opts)
}

/// Launches the real install for play: the game uses the player's own saves.
pub fn play(install: &game::GameInstall, run_dir: &Path, opts: LaunchOptions<'_>) -> Result<Launched, CliError> {
    fs::create_dir_all(run_dir).map_err(|e| CliError::new("io", e.to_string()))?;
    spawn(install, run_dir, None, opts)
}

fn spawn(
    install: &game::GameInstall,
    run_dir: &Path,
    isolated_home: Option<&Path>,
    opts: LaunchOptions<'_>,
) -> Result<Launched, CliError> {
    if let Some(pid) = testbed::read_pid(run_dir)
        && testbed::process_alive(pid)
    {
        return Err(CliError::new("running", format!("a game started from here is already running (pid {pid})")));
    }
    let agent = if opts.no_agent {
        None
    } else {
        let a = opts
            .agent
            .map(Path::to_path_buf)
            .or_else(default_agent)
            .ok_or_else(|| CliError::new("no-agent", format!("agent library not found; pass --agent or set {AGENT_ENV}")))?;
        Some(fs::canonicalize(&a).map_err(|e| CliError::new("no-agent", format!("{}: {e}", a.display())))?)
    };
    let log = run_dir.join("agent.log");
    let capture = run_dir.join("captured.jsonl");
    let game_log = File::create(run_dir.join("game.log")).map_err(|e| CliError::new("io", e.to_string()))?;
    let game_err = game_log.try_clone().map_err(|e| CliError::new("io", e.to_string()))?;

    let mut cmd = Command::new(&install.exe);
    cmd.current_dir(&install.dir)
        .args(&opts.args)
        .env("TGCOOP_LOG", &log)
        .env("TGCOOP_CAPTURE", &capture)
        .env("TGCOOP_CONTROL", run_dir.join("control.json"))
        .env("SteamAppId", game::APP_ID.to_string())
        .env("SteamGameId", game::APP_ID.to_string())
        .stdin(Stdio::null())
        .stdout(game_log)
        .stderr(game_err);
    for (k, v) in &opts.extra_env {
        cmd.env(k, v);
    }
    platform_env(&mut cmd, isolated_home, agent.as_deref())?;
    let log_len_before = fs::metadata(&log).map(|m| m.len()).unwrap_or(0);
    let mut child = cmd.spawn().map_err(|e| CliError::new("spawn", format!("{}: {e}", install.exe.display())))?;
    let pid = child.id();
    fs::write(run_dir.join("pid"), pid.to_string()).map_err(|e| CliError::new("io", e.to_string()))?;

    #[cfg(windows)]
    {
        // The game is suspended: load the agent and install its hooks, then resume.
        let started = match &agent {
            Some(dll) => crate::inject_windows::inject_and_start(&child, dll),
            None => Ok(()),
        };
        if let Err(e) = started.and_then(|()| crate::inject_windows::resume(pid)) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(e);
        }
    }

    // Watch the start-up: the agent must report in, and a testbed's game must not open
    // anything in the owner's real data folder. Either failure kills it hard: a graceful
    // stop makes the game save, which is the very write the check exists to prevent.
    let guard = isolated_home.and_then(|_| testbed::real_home().map(|h| testbed::game_data_dir(&h)));
    if let Err(e) = verify_startup(&mut child, &log, log_len_before, agent.is_some(), guard.as_deref()) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(e);
    }
    let exit_code = if opts.wait {
        child.wait().ok().and_then(|s| s.code())
    } else {
        None
    };
    Ok(Launched {
        pid,
        run_dir: run_dir.to_path_buf(),
        agent,
        log,
        capture,
        exit_code,
    })
}

#[cfg(target_os = "linux")]
fn platform_env(cmd: &mut Command, isolated_home: Option<&Path>, agent: Option<&Path>) -> Result<(), CliError> {
    // The game derives its data folder from HOME and ignores XDG_DATA_HOME (observed
    // 2026-12-10: with XDG_DATA_HOME set, it opened the owner's real save). So a testbed
    // gets its own HOME; the agent checks it against TGCOOP_TESTBED_HOME.
    if let Some(home) = isolated_home {
        if !home.is_dir() {
            return Err(violation("no-home", format!("{} is missing: recreate the testbed", home.display())));
        }
        cmd.env("HOME", home)
            .env("TGCOOP_TESTBED_HOME", home)
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_CACHE_HOME", home.join(".cache"));
    }
    if let Some(agent) = agent {
        // LD_PRELOAD splits its list on spaces and colons, so the agent is reached
        // through a link at a path without either.
        let link = preload_link(agent)?;
        cmd.env("LD_PRELOAD", link);
    } else {
        cmd.env_remove("LD_PRELOAD");
    }
    Ok(())
}

/// A link to the agent at `$XDG_RUNTIME_DIR/tgcoop/libtgcoop_agent.so`.
#[cfg(target_os = "linux")]
fn preload_link(agent: &Path) -> Result<PathBuf, CliError> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let dir = runtime.join("tgcoop");
    fs::create_dir_all(&dir).map_err(|e| CliError::new("io", e.to_string()))?;
    let link = dir.join(agent_file_name());
    let _ = fs::remove_file(&link);
    std::os::unix::fs::symlink(agent, &link).map_err(|e| CliError::new("io", e.to_string()))?;
    let text = link.to_string_lossy();
    if text.contains([' ', ':', '\t']) {
        return Err(violation("bad-preload-path", format!("`{text}` contains a space or colon")));
    }
    Ok(link)
}

#[cfg(windows)]
fn platform_env(cmd: &mut Command, _isolated_home: Option<&Path>, _agent: Option<&Path>) -> Result<(), CliError> {
    use std::os::windows::process::CommandExt;
    // Started suspended: the agent's hooks go in before the game runs any code.
    const CREATE_SUSPENDED: u32 = 0x0000_0004;
    cmd.creation_flags(CREATE_SUSPENDED);
    Ok(())
}

#[cfg(not(any(target_os = "linux", windows)))]
fn platform_env(_cmd: &mut Command, _isolated_home: Option<&Path>, _agent: Option<&Path>) -> Result<(), CliError> {
    Err(CliError::new("unsupported", "launching is implemented for Linux and Windows"))
}

/// Start-up checks, polled until VERIFY_SECS: the agent's "loaded" line appears in its
/// log (when an agent was requested), and no open file of the game lies in the owner's
/// real data folder.
fn verify_startup(
    child: &mut std::process::Child,
    log: &Path,
    log_from: u64,
    want_agent: bool,
    real_data: Option<&Path>,
) -> Result<(), CliError> {
    let start = std::time::Instant::now();
    let mut agent_seen = !want_agent;
    while start.elapsed().as_secs() < VERIFY_SECS {
        if let Ok(Some(status)) = child.try_wait() {
            return Err(CliError::new("exited", format!("the game exited during start-up ({status})")));
        }
        if let Some(real) = real_data
            && let Some(path) = open_file_under(child.id(), real)
        {
            return Err(violation(
                "isolation-leak",
                format!("the game opened {} in the owner's data folder; killed it", path.display()),
            ));
        }
        if !agent_seen {
            agent_seen = fs::read(log)
                .map(|b| b.get(log_from as usize..).is_some_and(|new| new.windows(12).any(|w| w == b"agent loaded")))
                .unwrap_or(false);
            if !agent_seen && start.elapsed().as_millis() > AGENT_LOAD_DEADLINE_MS {
                return Err(violation("agent-not-loaded", "the agent did not report in; killed the game".into()));
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    Ok(())
}

/// First open file of `pid` under `dir`, if any (Linux: /proc/<pid>/fd).
fn open_file_under(pid: u32, dir: &Path) -> Option<PathBuf> {
    let entries = fs::read_dir(format!("/proc/{pid}/fd")).ok()?;
    entries
        .flatten()
        .filter_map(|e| fs::read_link(e.path()).ok())
        .find(|target| target.starts_with(dir))
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn leak_detector_sees_an_open_file_and_nothing_else() {
        let base = std::env::temp_dir().join(format!("tgcoop-leak-test-{}", std::process::id()));
        let watched = base.join("owner-data");
        let other = base.join("elsewhere");
        fs::create_dir_all(&watched).unwrap();
        fs::create_dir_all(&other).unwrap();
        let me = std::process::id();
        assert_eq!(open_file_under(me, &watched), None, "control: nothing open yet");

        let planted = watched.join("history.json");
        let handle = File::create(&planted).unwrap();
        assert_eq!(open_file_under(me, &watched), Some(planted.clone()), "the planted open file is found");
        assert_eq!(open_file_under(me, &other), None, "an unrelated folder is not reported");
        drop(handle);
        assert_eq!(open_file_under(me, &watched), None, "closed again");
        fs::remove_dir_all(&base).unwrap();
    }
}

/// Stops the game a testbed started, after checking the PID still belongs to it.
pub fn stop(dir: &Path) -> Result<u32, CliError> {
    testbed::load(dir)?;
    let pid = testbed::read_pid(dir).ok_or_else(|| CliError::new("not-running", "no pid recorded"))?;
    if !testbed::process_alive(pid) {
        return Err(CliError::new("not-running", format!("pid {pid} is not running")));
    }
    let exe = fs::read_link(format!("/proc/{pid}/exe")).map_err(|e| CliError::new("io", e.to_string()))?;
    let expected = fs::canonicalize(dir.join("game")).map_err(|e| CliError::new("io", e.to_string()))?;
    if !exe.starts_with(&expected) {
        return Err(CliError::new(
            "not-ours",
            format!("pid {pid} runs {}, not this testbed's game; not stopping it", exe.display()),
        ));
    }
    let status = Command::new("kill").arg("-TERM").arg(pid.to_string()).status();
    match status {
        Ok(s) if s.success() => Ok(pid),
        _ => Err(CliError::new("kill", format!("could not stop pid {pid}"))),
    }
}
