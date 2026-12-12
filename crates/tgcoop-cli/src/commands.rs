//! The commands. Each returns a [`Report`] (data + text) or a [`CliError`].

use std::fmt::Write as _;
use std::path::Path;

use serde::Serialize;
use tgcoop_core::analysis::{self, Analysis, HookResolution, HookStatus};
use tgcoop_core::catalog::{self, BuildStatus};
use tgcoop_core::game::{self, GameInstall, Identity, Platform};
use tgcoop_core::i18n;
use tgcoop_core::steam::AppManifest;

use crate::launch::{self, LaunchOptions};
use crate::output::{CliError, Report, hex};
use crate::testbed;

/// `tgcoop testbed create <name>`
pub fn testbed_create(root: Option<&Path>, name: &str, game_dir: Option<&Path>) -> Result<Report, CliError> {
    let root = testbed::root(root)?;
    let source = match game_dir {
        Some(d) => d.to_path_buf(),
        None => game::locate_via_steam()
            .into_iter()
            .flatten()
            .next()
            .map(|i| i.dir)
            .ok_or_else(|| CliError::new("game-not-found", "Tiny Glade not found; pass --game-dir"))?,
    };
    let tb = testbed::create(&root, name, &source)?;
    let dir = testbed::dir_of(&root, name)?;
    let text = format!(
        "testbed `{name}` created at {}\n  {} files ({}) from {}\n",
        dir.display(),
        tb.files,
        tb.mode,
        source.display()
    );
    Ok(Report::new("tgcoop.testbed.create.v1", serde_json::json!({ "dir": dir, "testbed": tb }), text))
}

/// `tgcoop testbed list`
pub fn testbed_list(root: Option<&Path>) -> Result<Report, CliError> {
    let root = testbed::root(root)?;
    let all = testbed::list(&root);
    let mut text = format!("{} testbed(s) in {}\n", all.len(), root.display());
    let mut rows = Vec::new();
    for (dir, tb) in &all {
        let pid = testbed::read_pid(dir).filter(|p| testbed::process_alive(*p));
        let _ = writeln!(
            text,
            "  {:16} {}  {}",
            tb.name,
            pid.map_or("stopped".to_string(), |p| format!("running (pid {p})")),
            dir.display()
        );
        rows.push(serde_json::json!({ "dir": dir, "testbed": tb, "running_pid": pid }));
    }
    Ok(Report::new("tgcoop.testbed.list.v1", serde_json::json!({ "root": root, "testbeds": rows }), text))
}

/// `tgcoop testbed remove <name>`
pub fn testbed_remove(root: Option<&Path>, name: &str) -> Result<Report, CliError> {
    let root = testbed::root(root)?;
    let dir = testbed::remove(&root, name)?;
    Ok(Report::new(
        "tgcoop.testbed.remove.v1",
        serde_json::json!({ "removed": dir }),
        format!("removed {}\n", dir.display()),
    ))
}

/// `tgcoop launch --testbed <name>`
pub fn launch(root: Option<&Path>, name: &str, opts: LaunchOptions<'_>) -> Result<Report, CliError> {
    let root = testbed::root(root)?;
    let dir = testbed::dir_of(&root, name)?;
    let l = launch::launch(&dir, opts)?;
    let mut text = format!("started `{name}`: pid {}\n", l.pid);
    match &l.agent {
        Some(a) => {
            let _ = writeln!(text, "  agent    {}", a.display());
        }
        None => {
            let _ = writeln!(text, "  agent    none");
        }
    }
    for m in &l.mods {
        let _ = writeln!(text, "  mod      {}", m.display());
    }
    if l.coop_off.is_some() {
        let _ = writeln!(text, "  co-op    off: a game build the mod does not know (see the message above)");
    }
    let _ = writeln!(text, "  log      {}", l.log.display());
    let _ = writeln!(text, "  capture  {}", l.capture.display());
    if let Some(code) = l.exit_code {
        let _ = writeln!(text, "  exited   code {code}");
    }
    Ok(Report::new("tgcoop.launch.v1", l, text))
}

/// `tgcoop agent [--testbed <name>] <action>` (without a testbed: the game `tgcoop play` runs)
#[allow(clippy::too_many_arguments)] // one per option of the command line
pub fn agent(
    root: Option<&Path>,
    name: Option<&str>,
    cmd: &str,
    file: Option<&Path>,
    as_local: bool,
    as_player: bool,
    steam_id: Option<&str>,
    extra: serde_json::Value,
) -> Result<Report, CliError> {
    let dir = match name {
        Some(name) => {
            let dir = testbed::dir_of(&testbed::root(root)?, name)?;
            testbed::load(&dir)?;
            dir
        }
        None => play_dir()?,
    };
    let step = match file {
        Some(f) => {
            let text = std::fs::read_to_string(f).map_err(|e| CliError::new("io", format!("{}: {e}", f.display())))?;
            let v: serde_json::Value =
                serde_json::from_str(text.trim()).map_err(|e| CliError::new("bad-step", e.to_string()))?;
            // Accept a bare step or a captured.jsonl line {"seq":..,"step":{..}}.
            Some(v.get("step").cloned().unwrap_or(v))
        }
        None => None,
    };
    let data = crate::agent::command(&dir, cmd, step, as_local, as_player, steam_id, extra)?;
    let text = format!("{}\n", serde_json::to_string_pretty(&data).unwrap_or_default());
    Ok(Report::new("tgcoop.agent.v1", data, text))
}

/// `tgcoop play`
pub fn play(game_dir: Option<&Path>, opts: LaunchOptions<'_>) -> Result<Report, CliError> {
    let install = match game_dir {
        Some(d) => game::inspect(d, None).map_err(|e| CliError::new("game", e.to_string()))?,
        None => game::locate_via_steam()
            .into_iter()
            .flatten()
            .next()
            .ok_or_else(|| CliError::new("game-not-found", "Tiny Glade not found; pass --game-dir"))?,
    };
    let run_dir = play_dir()?;
    if opts.notify && opts.wait {
        eprintln!("tgcoop: starting Tiny Glade with TinyGladeCoop {}", tgcoop_core::VERSION);
        eprintln!("tgcoop: keep this window open while you play / не закривай це вікно, поки граєш");
    }
    let l = launch::play(&install, &run_dir, opts)?;
    let mut text = format!("Tiny Glade ran: pid {}\n", l.pid);
    let _ = writeln!(text, "  game     {}", install.dir.display());
    let _ = writeln!(text, "  log      {}", l.log.display());
    if let Some(code) = l.exit_code {
        let _ = writeln!(text, "  exited   code {code}");
    }
    Ok(Report::new("tgcoop.play.v1", l, text))
}

/// The launch options line that makes Steam start the game through this tgcoop.
pub fn steam_launch_options() -> Option<String> {
    let exe = std::env::current_exe().ok()?;
    Some(format!("\"{}\" steam %command%", exe.display()))
}

/// `tgcoop steam %command%`: Steam starts the game through tgcoop (the player put that in
/// the game's launch options), so its Play button and accepted invites get the mod. The
/// invite Steam appends to the game's arguments becomes the agent's join; Steam's own
/// environment (its overlay, its runtime) is kept.
pub fn steam(command: &[String]) -> Result<Report, CliError> {
    let is_game = |a: &String| {
        Path::new(a)
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("tiny-glade") || n.eq_ignore_ascii_case("tiny-glade.exe"))
    };
    let at = command.iter().position(is_game).ok_or_else(|| {
        CliError::new("no-game", format!("Steam's command names no Tiny Glade executable: {command:?}"))
    })?;
    if at > 0 {
        eprintln!("tgcoop: ignoring what Steam put before the game: {:?}", &command[..at]);
    }
    let exe = Path::new(&command[at]);
    let dir = exe.parent().ok_or_else(|| CliError::new("no-game", "the game path has no folder"))?;
    let install = game::inspect(dir, None).map_err(|e| CliError::new("game", e.to_string()))?;
    let (host, args) = tgcoop_core::steam::connect::split_invite(&command[at + 1..]);
    let mut env = vec![(launch::FROM_STEAM_ENV.to_owned(), "1".to_owned())];
    if let Some(h) = host {
        env.push(("TGCOOP_JOIN_STEAM".into(), h.to_string()));
    }
    let run_dir = play_dir()?;
    let l = launch::play(
        &install,
        &run_dir,
        LaunchOptions { agent: None, no_agent: false, wait: true, extra_env: env, args, notify: false },
    )?;
    let mut text = format!("Tiny Glade ran (started by Steam): pid {}\n", l.pid);
    if let Some(h) = host {
        let _ = writeln!(text, "  invite   joined {h}");
    }
    Ok(Report::new("tgcoop.play.v1", l, text))
}

fn play_dir() -> Result<std::path::PathBuf, CliError> {
    testbed::tool_home()
        .map(|h| h.join("play"))
        .ok_or_else(|| CliError::new("no-home", "no user data folder for the play run"))
}

/// `tgcoop stop --play`
pub fn stop_play() -> Result<Report, CliError> {
    let dir = play_dir()?;
    let pid = testbed::read_pid(&dir).ok_or_else(|| CliError::new("not-running", "no game started with tgcoop play"))?;
    if !testbed::process_alive(pid) {
        return Err(CliError::new("not-running", format!("pid {pid} is not running")));
    }
    let ok = if cfg!(windows) {
        std::process::Command::new("taskkill").args(["/PID", &pid.to_string()]).status()
    } else {
        std::process::Command::new("kill").args(["-TERM", &pid.to_string()]).status()
    }
    .map(|s| s.success())
    .unwrap_or(false);
    if !ok {
        return Err(CliError::new("kill", format!("could not stop pid {pid}")));
    }
    Ok(Report::new("tgcoop.stop.v1", serde_json::json!({ "stopped_pid": pid }), format!("asked pid {pid} to close\n")))
}

/// `tgcoop stop --testbed <name>`
pub fn stop(root: Option<&Path>, name: &str) -> Result<Report, CliError> {
    let root = testbed::root(root)?;
    let dir = testbed::dir_of(&root, name)?;
    let pid = launch::stop(&dir)?;
    Ok(Report::new(
        "tgcoop.stop.v1",
        serde_json::json!({ "stopped_pid": pid }),
        format!("sent SIGTERM to pid {pid}\n"),
    ))
}

#[derive(Serialize)]
#[serde(rename_all = "kebab-case")]
enum Verdict {
    /// Known, supported build; every required hook resolves.
    Ready,
    /// Known build whose hooks are still being mapped.
    InAnalysis,
    /// Known build co-op runs on as a test version.
    Testing,
    /// Not in the catalog, but every required hook resolves: may work, untested.
    UnknownBuild,
    /// A required hook is missing, or the build is marked broken.
    Unsupported,
    /// This platform's executables cannot be analyzed yet.
    NotAnalyzable,
}

impl Verdict {
    fn explain(&self) -> &'static str {
        match self {
            Verdict::Ready => "ready: this build is supported",
            Verdict::InAnalysis => {
                "in analysis: the hooks of this build are being mapped; co-op does not run on it yet"
            }
            Verdict::Testing => "testing: co-op runs on this build (test version: report what goes wrong)",
            Verdict::UnknownBuild => {
                "unknown build: every required hook was found, but this build was never tested"
            }
            Verdict::Unsupported => "unsupported: the mod cannot hook this build",
            Verdict::NotAnalyzable => "not analyzable yet: support for this platform's executable is in progress",
        }
    }
}

#[derive(Serialize)]
struct InstallReport {
    install: GameInstall,
    identity: Identity,
    hooks: Option<Vec<HookResolution>>,
    hooks_error: Option<String>,
    languages: Languages,
    verdict: Verdict,
}

/// The game's languages, and which of them the mod's text (the Invite button) lacks.
#[derive(Serialize)]
struct Languages {
    game: Vec<String>,
    untranslated: Vec<String>,
    error: Option<String>,
}

fn languages(dir: &Path) -> Languages {
    match i18n::game_languages(dir) {
        Ok(game) => Languages {
            untranslated: i18n::untranslated(&game).into_iter().map(String::from).collect(),
            game,
            error: None,
        },
        Err(e) => Languages {
            game: Vec::new(),
            untranslated: Vec::new(),
            error: Some(format!("cannot list assets/lang: {e}")),
        },
    }
}

/// `tgcoop doctor`
pub fn doctor(game_dir: Option<&Path>) -> Result<Report, CliError> {
    let found: Vec<Result<GameInstall, game::GameError>> = match game_dir {
        Some(dir) => vec![game::inspect(dir, manifest_next_to(dir))],
        None => game::locate_via_steam(),
    };
    if found.is_empty() {
        return Err(CliError::new(
            "game-not-found",
            "Tiny Glade was not found in any Steam library; pass --game-dir <folder>",
        ));
    }
    let specs = catalog::hooks().map_err(|e| CliError::new("catalog", e.to_string()))?;

    let mut reports = Vec::new();
    let mut problems = Vec::new();
    for item in found {
        let install = match item {
            Ok(install) => install,
            Err(e) => {
                problems.push(e.to_string());
                continue;
            }
        };
        let identity = game::identify(&install).map_err(|e| CliError::new("identify", e.to_string()))?;
        let (hooks, hooks_error) = match install.platform {
            Platform::LinuxX86_64 | Platform::WindowsX86_64 => match resolve_hooks(&install.exe, &specs) {
                Ok(h) => (Some(h), None),
                Err(e) => (None, Some(e)),
            },
            _ => (None, Some("analysis of this platform's executable is not implemented yet".into())),
        };
        let verdict = verdict(&identity, hooks.as_deref());
        let languages = languages(&install.dir);
        reports.push(InstallReport {
            install,
            identity,
            hooks,
            hooks_error,
            languages,
            verdict,
        });
    }
    if reports.is_empty() {
        return Err(CliError::new("game-not-found", problems.join("; ")));
    }

    let mut text = String::new();
    let _ = writeln!(text, "Tiny Glade: {} install(s) found\n", reports.len());
    for r in &reports {
        render_install(&mut text, r);
    }
    for p in &problems {
        let _ = writeln!(text, "  skipped: {p}");
    }
    if let Some(line) = steam_launch_options() {
        let _ = writeln!(text, "To start the game with the mod from Steam (its Play button, accepted invites),");
        let _ = writeln!(text, "put this in Steam > Tiny Glade > Properties > Launch options:");
        let _ = writeln!(text, "  {line}\n");
    }
    let ready = reports.iter().any(|r| matches!(r.verdict, Verdict::Ready | Verdict::Testing));
    let mut report = Report::new(
        "tgcoop.doctor.v1",
        serde_json::json!({ "installs": reports, "skipped": problems }),
        text,
    );
    report.failed_check = !ready;
    Ok(report)
}

fn manifest_next_to(dir: &Path) -> Option<AppManifest> {
    // <library>/steamapps/common/<installdir> -> <library>/steamapps/appmanifest_<id>.acf
    let steamapps = dir.parent()?.parent()?;
    let text = std::fs::read_to_string(steamapps.join(format!("appmanifest_{}.acf", game::APP_ID))).ok()?;
    AppManifest::parse(&text).ok()
}

fn resolve_hooks(exe: &Path, specs: &[catalog::HookSpec]) -> Result<Vec<HookResolution>, String> {
    let map = analysis::map_file(exe).map_err(|e| e.to_string())?;
    let a = open(&map, exe).map_err(|e| e.message)?;
    Ok(a.resolve_hooks(specs))
}

fn verdict(identity: &Identity, hooks: Option<&[HookResolution]>) -> Verdict {
    let Some(hooks) = hooks else {
        return Verdict::NotAnalyzable;
    };
    let required_ok = hooks.iter().filter(|h| h.required).all(HookResolution::is_resolved);
    match (&identity.known, required_ok) {
        (_, false) => Verdict::Unsupported,
        (Some(k), true) => match k.status {
            BuildStatus::Supported => Verdict::Ready,
            BuildStatus::InAnalysis => Verdict::InAnalysis,
            BuildStatus::Testing => Verdict::Testing,
            BuildStatus::Broken => Verdict::Unsupported,
        },
        (None, true) => Verdict::UnknownBuild,
    }
}

fn render_install(text: &mut String, r: &InstallReport) {
    let i = &r.identity;
    let _ = writeln!(text, "  folder    {}", r.install.dir.display());
    if let Some(m) = &r.install.steam {
        let depots: Vec<String> = m.depots.iter().map(|(d, _)| d.to_string()).collect();
        let _ = writeln!(
            text,
            "  steam     build {}, depot {}, {}",
            m.build_id.map_or("?".into(), |b| b.to_string()),
            depots.join("+"),
            if m.is_fully_installed() { "fully installed" } else { "NOT fully installed" }
        );
    }
    let exe_name = r.install.exe.file_name().map(|n| n.to_string_lossy()).unwrap_or_default();
    let _ = writeln!(
        text,
        "  exe       {exe_name} ({}, {:.1} MB)",
        i.platform.as_str(),
        i.exe_size as f64 / 1e6
    );
    let _ = writeln!(text, "  sha256    {}", i.exe_sha256);
    match &i.known {
        Some(k) => {
            let _ = writeln!(text, "  catalog   known build: {} (checked {})", k.status.as_str(), k.checked);
        }
        None => {
            let _ = writeln!(text, "  catalog   not a known build");
        }
    }
    for w in &i.warnings {
        let _ = writeln!(text, "  warning   {w}");
    }
    match (&r.hooks, &r.hooks_error) {
        (Some(hooks), _) => {
            let resolved = hooks.iter().filter(|h| h.is_resolved()).count();
            let req: Vec<_> = hooks.iter().filter(|h| h.required).collect();
            let req_ok = req.iter().filter(|h| h.is_resolved()).count();
            let _ = writeln!(
                text,
                "  hooks     {resolved} of {} resolved, required {req_ok} of {}",
                hooks.len(),
                req.len()
            );
            for h in hooks.iter().filter(|h| !h.is_resolved()) {
                let _ = writeln!(text, "            not resolved: {} ({})", h.id, status_reason(&h.status));
            }
        }
        (None, Some(e)) => {
            let _ = writeln!(text, "  hooks     not checked: {e}");
        }
        (None, None) => {}
    }
    let l = &r.languages;
    match &l.error {
        Some(e) => {
            let _ = writeln!(text, "  languages {e}");
        }
        None if l.untranslated.is_empty() => {
            let _ = writeln!(text, "  languages {} in the game, the Invite button has text for all", l.game.len());
        }
        None => {
            let _ = writeln!(
                text,
                "  languages {} in the game; the Invite button has no text for {} (shows English or a near language)",
                l.game.len(),
                l.untranslated.join(", ")
            );
        }
    }
    let _ = writeln!(text, "  verdict   {}\n", r.verdict.explain());
}

fn status_reason(status: &HookStatus) -> String {
    match status {
        HookStatus::Resolved { addr, .. } => hex(*addr),
        HookStatus::Missing { reason } => reason.clone(),
        HookStatus::Ambiguous { candidates, reason } => format!("{reason}: {} candidates", candidates.len()),
    }
}

fn map(exe: &Path) -> Result<analysis::Mmap, CliError> {
    analysis::map_file(exe).map_err(|e| CliError::new("open", e.to_string()))
}

/// Parses an executable: ELF from its own symbol table; PE with the PDB it names (looked
/// for next to the executable), which must match it.
fn open<'a>(map: &'a analysis::Mmap, exe: &Path) -> Result<Analysis<'a>, CliError> {
    let err = |e: analysis::AnalysisError| CliError::new("analysis", e.to_string());
    if !map.starts_with(b"MZ") {
        return Analysis::new(map).map_err(err);
    }
    let named = analysis::pdb_file_name(map).ok_or_else(|| CliError::new("no-pdb", "the executable names no PDB"))?;
    let pdb_path = exe.with_file_name(&named);
    let pdb = analysis::map_file(&pdb_path)
        .map_err(|e| CliError::new("no-pdb", format!("{named} next to the executable: {e}")))?;
    Analysis::with_pdb(map, &pdb).map_err(err)
}

/// `tgcoop analyze hooks <exe>`
pub fn analyze_hooks(exe: &Path) -> Result<Report, CliError> {
    let specs = catalog::hooks().map_err(|e| CliError::new("catalog", e.to_string()))?;
    let map = map(exe)?;
    let a = open(&map, exe)?;
    let hooks = a.resolve_hooks(&specs);
    let site_specs = catalog::call_sites().map_err(|e| CliError::new("catalog", e.to_string()))?;
    let sites: Vec<_> = site_specs.iter().map(|s| a.resolve_call_site(s)).collect();
    let mut text = String::new();
    for h in &hooks {
        let mark = if h.is_resolved() { "ok " } else if h.required { "MISSING" } else { "missing" };
        let _ = writeln!(text, "{mark:8} {:32} {}", h.id, status_reason(&h.status));
    }
    for s in &sites {
        match (&s.site, &s.error) {
            (Some(site), _) => {
                let args: Vec<String> = a
                    .abi()
                    .arg_names()
                    .iter()
                    .zip(site.args.iter())
                    .filter_map(|(r, v)| {
                        v.map(|v| match v {
                            analysis::ArgValue::Addr(x) => format!("{r}=&{}", hex(x)),
                            analysis::ArgValue::Imm(x) => format!("{r}={x}"),
                        })
                    })
                    .collect();
                let _ = writeln!(text, "{:8} {:32} call {} at {} [{}]", "ok", s.id, hex(site.target), hex(site.at), args.join(" "));
            }
            (None, err) => {
                let mark = if s.required { "MISSING" } else { "missing" };
                let _ = writeln!(text, "{mark:8} {:32} {}", s.id, err.as_deref().unwrap_or(""));
            }
        }
    }
    let steam_slot = a.steam_import_slot(&map, analysis::STEAM_CALLBACK_IMPORT);
    let _ = writeln!(
        text,
        "{:8} {:32} {}",
        if steam_slot.is_some() { "ok" } else { "missing" },
        "import.steam_callbacks",
        steam_slot.map_or("no import slot (Steam invites will not work)".into(), |s| format!(
            "{} slot {}",
            analysis::STEAM_CALLBACK_IMPORT,
            hex(s)
        ))
    );
    let required_missing = hooks.iter().filter(|h| h.required && !h.is_resolved()).count()
        + sites.iter().filter(|s| s.required && s.site.is_none()).count();
    let _ = writeln!(
        text,
        "\n{} of {} hooks resolved; {required_missing} required missing ({} symbols indexed)",
        hooks.iter().filter(|h| h.is_resolved()).count(),
        hooks.len(),
        a.symbol_count()
    );
    let mut report = Report::new(
        "tgcoop.analyze.hooks.v1",
        serde_json::json!({ "exe": exe, "symbols": a.symbol_count(), "hooks": hooks, "call_sites": sites }),
        text,
    );
    report.failed_check = required_missing > 0;
    Ok(report)
}

/// `tgcoop analyze symbols <exe> <pattern>`
pub fn analyze_symbols(exe: &Path, pattern: &str, limit: usize) -> Result<Report, CliError> {
    let map = map(exe)?;
    let a = open(&map, exe)?;
    let hits = a.search(pattern);
    let total = hits.len();
    let shown: Vec<_> = hits.into_iter().take(limit).collect();
    let mut text = String::new();
    for s in &shown {
        let _ = writeln!(text, "{:>12} {:>8}  {}", hex(s.addr), s.size, s.name);
    }
    let _ = writeln!(text, "\n{} shown of {total} matching", shown.len());
    Ok(Report::new(
        "tgcoop.analyze.symbols.v1",
        serde_json::json!({ "pattern": pattern, "total": total, "symbols": shown }),
        text,
    ))
}

/// `tgcoop analyze callers <exe> <function|0xaddr>`
pub fn analyze_callers(exe: &Path, function: &str) -> Result<Report, CliError> {
    let map = map(exe)?;
    let a = open(&map, exe)?;
    let target = match function.strip_prefix("0x") {
        Some(hex_addr) => u64::from_str_radix(hex_addr, 16).map_err(|e| CliError::new("bad-address", e.to_string()))?,
        None => {
            let syms = a.lookup(function);
            match syms.as_slice() {
                [one] => one.addr,
                [] => return Err(CliError::new("not-found", format!("no symbol `{function}`"))),
                many => {
                    return Err(CliError::new(
                        "ambiguous",
                        format!("{} symbols named `{function}`; pass an address", many.len()),
                    ));
                }
            }
        }
    };
    let callers = a.callers_of(target);
    let mut text = format!("{} call site(s) reach {}\n", callers.len(), hex(target));
    let rows: Vec<_> = callers
        .iter()
        .map(|(f, c)| {
            let _ = writeln!(text, "  {:>10}  {:9} in {}", hex(c.at), format!("{:?}", c.kind), f.name);
            serde_json::json!({ "function": f, "call": c })
        })
        .collect();
    Ok(Report::new(
        "tgcoop.analyze.callers.v1",
        serde_json::json!({ "target": target, "callers": rows }),
        text,
    ))
}

/// `tgcoop analyze calls <exe> <function>`
/// `tgcoop analyze counter`: the field a function increments in place (the agent reads the
/// game's wall id counter this way from `InnerWalls::new_wall`).
pub fn analyze_counter(exe: &Path, function: &str) -> Result<Report, CliError> {
    let map = map(exe)?;
    let a = open(&map, exe)?;
    let syms = a.lookup(function);
    let [sym] = syms.as_slice() else {
        return Err(CliError::new("not-found", format!("`{function}` has {} symbol(s), not one", syms.len())));
    };
    let code = a.bytes_of(sym).ok_or_else(|| CliError::new("no-code", "no code in the file for this symbol"))?;
    let offset = analysis::incremented_field(code, sym.addr).map_err(|e| CliError::new("no-counter", e))?;
    Ok(Report::new(
        "tgcoop.analyze.counter.v1",
        serde_json::json!({ "function": sym, "offset": offset }),
        format!("{} at {}: increments the field at +{offset:#x}\n", sym.name, hex(sym.addr)),
    ))
}

pub fn analyze_calls(exe: &Path, function: &str, index: usize) -> Result<Report, CliError> {
    let map = map(exe)?;
    let a = open(&map, exe)?;
    let syms = a.lookup(function);
    let Some(sym) = syms.get(index) else {
        return Err(CliError::new(
            "not-found",
            format!("`{function}` has {} symbol(s); index {index} does not exist", syms.len()),
        ));
    };
    let calls = a.calls(sym);
    let mut text = String::new();
    let _ = writeln!(text, "{} at {} ({} bytes), {} candidates with this name", sym.name, hex(sym.addr), sym.size, syms.len());
    for c in &calls {
        let target = c.target.map(hex).unwrap_or_else(|| "?".into());
        let name = c.target_name.as_deref().unwrap_or("");
        let _ = writeln!(text, "  {:>10}  {:9} {:>10}  {name}", hex(c.at), format!("{:?}", c.kind), target);
    }
    Ok(Report::new(
        "tgcoop.analyze.calls.v1",
        serde_json::json!({ "function": sym, "candidates": syms.len(), "calls": calls }),
        text,
    ))
}
