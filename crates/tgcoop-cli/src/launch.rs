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
/// Folder of code mods to load with the agent, instead of `mods` next to the agent.
pub const MODS_ENV: &str = "TGCOOP_MODS_DIR";

#[derive(Serialize)]
pub struct Launched {
    pub pid: u32,
    /// Folder with the agent's log, capture, control file and the pid.
    pub run_dir: PathBuf,
    pub agent: Option<PathBuf>,
    /// Code mods loaded with the agent (the `mods` folder next to it).
    pub mods: Vec<PathBuf>,
    /// Why the game started without the mod (a game build it does not know).
    pub coop_off: Option<String>,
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

/// Code mods to load after the agent: every library (`.dll` on Windows, `.so` elsewhere) in
/// the folder `TGCOOP_MODS_DIR` names, else in `mods` next to the agent; by file name.
pub fn code_mods(agent: &Path) -> Vec<PathBuf> {
    let dir = std::env::var_os(MODS_ENV)
        .map(PathBuf::from)
        .or_else(|| agent.parent().map(|d| d.join("mods")));
    let Some(dir) = dir else { return Vec::new() };
    let ext = if cfg!(windows) { "dll" } else { "so" };
    let mut mods: Vec<PathBuf> = fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().is_some_and(|e| e.eq_ignore_ascii_case(ext)))
        .filter_map(|p| fs::canonicalize(&p).ok())
        .collect();
    mods.sort();
    mods
}

pub struct LaunchOptions<'a> {
    pub agent: Option<&'a Path>,
    pub no_agent: bool,
    /// Wait for the game to exit, and start it again into a host's glade when the agent
    /// asks (after its player accepted an invite).
    pub wait: bool,
    pub extra_env: Vec<(String, String)>,
    pub args: Vec<String>,
    /// Show the session's progress on stderr while waiting.
    pub notify: bool,
}

/// Set when Steam started the game through `tgcoop steam`: Steam's environment (its overlay
/// in LD_PRELOAD, its runtime's libraries) is kept as it is.
pub const FROM_STEAM_ENV: &str = "TGCOOP_FROM_STEAM";

/// The file the agent writes when the game must restart into a received glade.
const RELAUNCH_FILE: &str = "relaunch.json";
/// The meta commander script that opens that glade at start-up.
const LOAD_GLADE_FILE: &str = "load-glade.ron";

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
    supervise(&install, dir, Some(&dir.join("home")), opts)
}

/// Launches the real install for play: the game uses the player's own saves.
pub fn play(install: &game::GameInstall, run_dir: &Path, opts: LaunchOptions<'_>) -> Result<Launched, CliError> {
    fs::create_dir_all(run_dir).map_err(|e| CliError::new("io", e.to_string()))?;
    supervise(install, run_dir, None, opts)
}

/// Runs the game; when it exits because the agent received a host's glade (its player
/// accepted an invite), starts it again straight into that glade (the game's own
/// `--mc` start-up script, `LoadSession`), with what the agent needs to resume.
fn supervise(
    install: &game::GameInstall,
    run_dir: &Path,
    isolated_home: Option<&Path>,
    opts: LaunchOptions<'_>,
) -> Result<Launched, CliError> {
    let relaunch = run_dir.join(RELAUNCH_FILE);
    let base_env = opts.extra_env.clone();
    let base_args = opts.args.clone();
    let mut env = base_env.clone();
    let mut args = base_args.clone();
    loop {
        let _ = fs::remove_file(&relaunch);
        let mut run_env = env.clone();
        run_env.push(("TGCOOP_RELAUNCH".into(), relaunch.to_string_lossy().into_owned()));
        let this = LaunchOptions {
            agent: opts.agent,
            no_agent: opts.no_agent,
            wait: opts.wait,
            extra_env: run_env,
            args: args.clone(),
            notify: opts.notify,
        };
        let launched = spawn(install, run_dir, isolated_home, this)?;
        let Ok(text) = fs::read_to_string(&relaunch) else { return Ok(launched) };
        if !opts.wait {
            return Ok(launched);
        }
        let info: serde_json::Value =
            serde_json::from_str(&text).map_err(|e| CliError::new("relaunch", format!("{RELAUNCH_FILE}: {e}")))?;
        let glade = info.get("glade").and_then(|g| g.as_str()).unwrap_or_default();
        if glade.len() != 36 || !glade.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
            return Err(CliError::new("relaunch", format!("{RELAUNCH_FILE} names no glade")));
        }
        let script = run_dir.join(LOAD_GLADE_FILE);
        fs::write(
            &script,
            format!("[\n    LoadSession(id: \"{glade}\", ignore_snapshot: false, skip_last_commands: 0),\n]\n"),
        )
        .map_err(|e| CliError::new("io", e.to_string()))?;
        let host = info.get("host_name").and_then(|h| h.as_str()).unwrap_or("the host");
        if opts.notify {
            eprintln!("tgcoop: {host}'s glade is copied; starting the game again in it");
        }
        args = base_args.clone();
        args.push("--mc".into());
        args.push(script.to_string_lossy().into_owned());
        env = base_env.iter().filter(|(k, _)| k != "TGCOOP_JOIN_STEAM").cloned().collect();
        env.push(("TGCOOP_RESUME".into(), info.to_string()));
    }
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
    // A game build the mod does not know: the game starts on its own (build_guard).
    let coop_off = if opts.no_agent {
        None
    } else {
        match crate::build_guard::check(install) {
            crate::build_guard::Verdict::Run => None,
            crate::build_guard::Verdict::Refuse(why) => {
                crate::build_guard::tell_player(&why);
                Some(why)
            }
        }
    };
    let agent = if opts.no_agent || coop_off.is_some() {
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
        .env("TGCOOP_GAME_LOG", run_dir.join("game.log"))
        .env("TGCOOP_CONTROL", run_dir.join("control.json"))
        .env("SteamAppId", game::APP_ID.to_string())
        .env("SteamGameId", game::APP_ID.to_string())
        .stdin(Stdio::null())
        .stdout(game_log)
        .stderr(game_err);
    for (k, v) in &opts.extra_env {
        cmd.env(k, v);
    }
    let mods = agent.as_deref().map(code_mods).unwrap_or_default();
    platform_env(&mut cmd, isolated_home, agent.as_deref(), &mods)?;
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
        // Then the code mods: one that does not start is reported and left out, the game
        // goes on.
        if started.is_ok() {
            for dll in &mods {
                if let Err(e) = crate::inject_windows::inject_and_start(&child, dll) {
                    eprintln!("tgcoop: mod {} not started: {}", dll.display(), e.message);
                }
            }
        }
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
    // The agent may end the game on purpose early (to restart it into a received glade):
    // that exit is announced by the relaunch file.
    let planned_exit = opts.extra_env.iter().find(|(k, _)| k == "TGCOOP_RELAUNCH").map(|(_, v)| PathBuf::from(v));
    if let Err(e) = verify_startup(&mut child, &log, log_len_before, agent.is_some(), guard.as_deref(), planned_exit.as_deref()) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(e);
    }
    let exit_code = if opts.wait {
        if opts.notify {
            follow_session(&mut child, &log, log_len_before)
        } else {
            child.wait().ok().and_then(|s| s.code())
        }
    } else {
        None
    };
    Ok(Launched {
        pid,
        run_dir: run_dir.to_path_buf(),
        agent,
        mods,
        coop_off,
        log,
        capture,
        exit_code,
    })
}

#[cfg(target_os = "linux")]
fn platform_env(cmd: &mut Command, isolated_home: Option<&Path>, agent: Option<&Path>, mods: &[PathBuf]) -> Result<(), CliError> {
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
    // The Steam overlay (Shift+Tab: friends, invites) is normally added by Steam when it
    // starts a game: its renderer library in LD_PRELOAD and its Vulkan layer switched on.
    // The game is started here instead, so the same is done here, unless Steam started
    // tgcoop itself (launch options): then its LD_PRELOAD is kept and only the agent added.
    let from_steam = cmd.get_envs().any(|(k, v)| k == FROM_STEAM_ENV && v.is_some());
    let overlay = if from_steam { None } else { steam_overlay() };
    // Started by Steam the overlay is Steam's own, and it too reads input through Xlib.
    // Inside Steam's container the game can still get the system's SDL2 (sdl2-compat over
    // SDL3, which picks Wayland: seen 2026-12-10), so X11 is asked for there as well.
    if from_steam {
        let chosen = std::env::var_os(VIDEO_DRIVER_ENV).is_some()
            || cmd.get_envs().any(|(k, v)| k == VIDEO_DRIVER_ENV && v.is_some());
        if !chosen && std::env::var_os("DISPLAY").is_some() {
            cmd.env(VIDEO_DRIVER_ENV, "x11");
        }
    }
    let mut preload: Vec<String> = Vec::new();
    if let Some(agent) = agent {
        // LD_PRELOAD splits its list on spaces and colons, so the agent is reached
        // through a link at a path without either.
        preload.push(preload_link(agent)?.to_string_lossy().into_owned());
    }
    for m in mods {
        preload.push(preload_link(m)?.to_string_lossy().into_owned());
    }
    if from_steam && let Ok(inherited) = std::env::var("LD_PRELOAD") {
        preload.extend(inherited.split([':', ' ']).filter(|p| !p.is_empty()).map(str::to_owned));
    }
    if let Some(renderer) = &overlay {
        preload.push(renderer.to_string_lossy().into_owned());
        cmd.env("ENABLE_VK_LAYER_VALVE_steam_overlay_1", "1")
            .env("SteamOverlayGameId", game::APP_ID.to_string());
        // The overlay takes the mouse and keyboard through Xlib (it hooks XNextEvent and
        // its kin), so the game must draw through X11. On a Wayland desktop the system's
        // SDL2 (sdl2-compat over SDL3) picks Wayland, and the overlay then shows but cannot
        // be clicked or closed (seen 2026-12-10). Under Steam the game gets X11 from the
        // runtime's SDL2. A driver the player chose is kept.
        let chosen = std::env::var_os(VIDEO_DRIVER_ENV).is_some()
            || cmd.get_envs().any(|(k, v)| k == VIDEO_DRIVER_ENV && v.is_some());
        if !chosen && std::env::var_os("DISPLAY").is_some() {
            cmd.env(VIDEO_DRIVER_ENV, "x11");
        }
    }
    if preload.is_empty() {
        cmd.env_remove("LD_PRELOAD");
    } else {
        cmd.env("LD_PRELOAD", preload.join(":"));
    }
    Ok(())
}

/// SDL's choice of window system (x11, wayland).
#[cfg(target_os = "linux")]
const VIDEO_DRIVER_ENV: &str = "SDL_VIDEODRIVER";

/// Steam's 64-bit overlay renderer, when Steam is installed at a path LD_PRELOAD can hold.
#[cfg(target_os = "linux")]
fn steam_overlay() -> Option<PathBuf> {
    tgcoop_core::steam::steam_roots()
        .into_iter()
        .map(|root| root.join("ubuntu12_64").join("gameoverlayrenderer.so"))
        .find(|p| p.is_file() && !p.to_string_lossy().contains([' ', ':', '\t']))
}

/// A link to the agent at `$XDG_RUNTIME_DIR/tgcoop/libtgcoop_agent.so`.
#[cfg(target_os = "linux")]
fn preload_link(library: &Path) -> Result<PathBuf, CliError> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let dir = runtime.join("tgcoop");
    fs::create_dir_all(&dir).map_err(|e| CliError::new("io", e.to_string()))?;
    let name = library.file_name().ok_or_else(|| CliError::new("io", format!("{}: no file name", library.display())))?;
    let link = dir.join(name);
    // Replaced atomically (a link under a private name, renamed over): two launches at
    // once must not trip over each other's remove-then-create.
    let tmp = dir.join(format!(".{}.{}", name.to_string_lossy(), std::process::id()));
    let _ = fs::remove_file(&tmp);
    std::os::unix::fs::symlink(library, &tmp).map_err(|e| CliError::new("io", e.to_string()))?;
    fs::rename(&tmp, &link).map_err(|e| CliError::new("io", e.to_string()))?;
    let text = link.to_string_lossy();
    if text.contains([' ', ':', '\t']) {
        return Err(violation("bad-preload-path", format!("`{text}` contains a space or colon")));
    }
    Ok(link)
}

#[cfg(windows)]
fn platform_env(cmd: &mut Command, _isolated_home: Option<&Path>, _agent: Option<&Path>, _mods: &[PathBuf]) -> Result<(), CliError> {
    use std::os::windows::process::CommandExt;
    // Started suspended: the agent's hooks go in before the game runs any code.
    const CREATE_SUSPENDED: u32 = 0x0000_0004;
    cmd.creation_flags(CREATE_SUSPENDED);
    Ok(())
}

#[cfg(not(any(target_os = "linux", windows)))]
fn platform_env(_cmd: &mut Command, _isolated_home: Option<&Path>, _agent: Option<&Path>, _mods: &[PathBuf]) -> Result<(), CliError> {
    Err(CliError::new("unsupported", "launching is implemented for Linux and Windows"))
}

/// Agent log lines a player wants to see while playing (who joined, what failed).
const SESSION_EVENTS: &[&str] = &[
    "joinable through Steam",
    "Steam ready",
    "joining ",
    "hosting",
    "is joining",
    "sent the glade",
    "receiving",
    "glade is installed",
    "welcomed by",
    "the session is live",
    "is in the session",
    " left",
    "refused",
    "could not",
    "cannot",
    "DIVERGED",
    "disconnected",
    "agent not started",
    "FAILED",
    "invite",
];

/// Waits for the game, printing the session's events from the agent's log.
fn follow_session(child: &mut std::process::Child, log: &Path, from: u64) -> Option<i32> {
    let mut seen = from as usize;
    loop {
        if let Ok(bytes) = fs::read(log)
            && bytes.len() > seen
        {
            let new = String::from_utf8_lossy(&bytes[seen..]).into_owned();
            if let Some(end) = new.rfind('\n') {
                for line in new[..=end].lines() {
                    // "<ms> tgcoop[<pid>] <message>"
                    let msg = line.splitn(3, ' ').nth(2).unwrap_or(line);
                    if SESSION_EVENTS.iter().any(|k| msg.contains(k)) {
                        eprintln!("tgcoop: {msg}");
                    }
                }
                seen += end + 1;
            }
        }
        match child.try_wait() {
            Ok(Some(status)) => return status.code(),
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(500)),
            Err(_) => return None,
        }
    }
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
    planned_exit: Option<&Path>,
) -> Result<(), CliError> {
    let start = std::time::Instant::now();
    let mut agent_seen = !want_agent;
    while start.elapsed().as_secs() < VERIFY_SECS {
        if let Ok(Some(status)) = child.try_wait() {
            if planned_exit.is_some_and(Path::exists) {
                return Ok(());
            }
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
