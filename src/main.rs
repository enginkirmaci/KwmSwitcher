//! KwmSwitcher — USB KVM switcher that flips monitor inputs over DDC/CI.
//!
//! Process modes:
//! - default: the gpui tray application
//! - `--supervise`: run the external supervisor (spawn + relaunch on crash)
//! - `--autostart`: the app was started by the login entries; pass it on so a
//!   duplicate login launch exits instead of opening the main window
//! - `--crash-test [native|managed]`: deliberately crash, to exercise the
//!   supervisor's relaunch behavior

mod autostart;
mod config;
mod ddc;
mod engine;
mod input_source;
mod instance;
mod logging;
mod paths;
mod supervisor;
mod tray;
mod ui;
mod usb;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();

    // Supervisor mode: spawn the app as a child and relaunch on crash.
    // Dispatched before any logging setup so the supervisor stays lightweight.
    if args.iter().any(|arg| arg == "--supervise") {
        let code = supervisor::run(&args);
        std::process::exit(code);
    }

    // `--autostart` marks a launch by the login entries (the .desktop file, the
    // Hyprland block). The supervisor forwards it to the child (it only strips
    // `--supervise`), and the child strips it here before anything else reads
    // argv, so the tag never reaches the crash-test parser.
    let launched_by_autostart = args.iter().any(|arg| arg == autostart::AUTOSTART_ARG);
    let args: Vec<String> = args
        .iter()
        .filter(|arg| arg.as_str() != autostart::AUTOSTART_ARG)
        .cloned()
        .collect();

    logging::init(paths::log_file(), log::LevelFilter::Debug);
    // A detached tray app has no terminal; but under a debugger (set
    // KWMSWITCHER_KEEP_STDERR=1) keep OS stderr so panic backtraces reach
    // the debug console instead of the log file.
    if std::env::var_os("KWMSWITCHER_KEEP_STDERR").is_none() {
        logging::redirect_stderr(&paths::stderr_log_file());
    }
    install_panic_hook();

    // Diagnostic hook: crash on demand so the supervisor's relaunch behavior
    // can be exercised. `native` aborts (SIGABRT, uncatchable from Rust code
    // paths); `managed` panics on a background thread.
    if let Some(mode) = crash_test_mode(&args) {
        log::warn!("Crash-test hook firing in '{mode}' mode");
        trigger_crash(&mode);
        return;
    }

    log::debug!("Starting KwmSwitcher application");
    if !instance::acquire() {
        // Another copy owns the app. Exit 0 either way, so a supervising
        // parent does not treat the hand-off as a crash.
        //
        // Only a launch the user asked for (launcher, terminal) may pop the
        // window: at login the entries start the app twice, and a duplicate
        // that still forwarded "open your window" would defeat Start minimized
        // to tray. A login duplicate exits silently.
        if launched_by_autostart {
            log::info!("Another KwmSwitcher instance is running; this autostart copy exits");
        } else if instance::notify_running_instance() {
            log::info!("Another KwmSwitcher instance is running; asked it to open its window");
        } else {
            log::info!("Another KwmSwitcher instance is already running; exiting");
        }
        return;
    }
    ui::run();
}

/// Returns the crash-test mode if `--crash-test` was passed.
fn crash_test_mode(args: &[String]) -> Option<String> {
    let index = args.iter().position(|arg| arg == "--crash-test")?;
    let mode = args
        .get(index + 1)
        .filter(|next| !next.starts_with('-'))
        .cloned()
        .unwrap_or_else(|| "native".into());
    Some(mode.to_lowercase())
}

fn trigger_crash(mode: &str) {
    // Give the log a moment to flush before the fault.
    std::thread::sleep(std::time::Duration::from_millis(200));
    if mode == "managed" {
        std::thread::Builder::new()
            .name("crash-test".into())
            .spawn(|| {
                panic!("crash-test: deliberate unhandled panic");
            })
            .expect("spawn crash thread");
        loop {
            std::thread::park();
        }
    }
    // Simulate an unrecoverable native fault the way a wedged i2c bus
    // would: immediate abort, bypassing unwind and exit handlers.
    std::process::abort();
}

/// Panics anywhere tear the process down with a non-zero exit so the
/// supervisor relaunches — matching the C# version's `UnhandledException`
/// behavior.
fn install_panic_hook() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        default_hook(info);
        let message = format!("Panic: {info}");
        // Deliberately not `log::error!`: the panic may have fired while the
        // logger's mutex was held, and re-locking it from the hook would hang
        // the process instead of exiting. `append_crash_log` opens its own
        // handle and never touches the logger.
        eprintln!("{message}");
        logging::append_crash_log(&paths::crash_log_file(), &message);
        std::process::exit(1);
    }));
}
