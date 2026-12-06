//! Autostart setup.
//!
//! Two mechanisms, exactly one of which is used per session:
//! - a FreeDesktop `.desktop` file in the user's autostart dir (GNOME, KDE,
//!   and systemd/uwsm sessions, whose `systemd-xdg-autostart-generator` turns
//!   it into `app-<name>@autostart.service`);
//! - on Omarchy, a managed block in `~/.config/hypr/autostart.lua`, for
//!   sessions that never process XDG autostart.
//!
//! Writing both made every login start the app twice: the second copy lost the
//! instance lock and — through the launch hand-off — opened the main window,
//! defeating "Start minimized to tray". So the Hyprland block is only written
//! when the session demonstrably does not consume the `.desktop` file, and an
//! existing redundant block is removed on the next start.

use std::path::{Path, PathBuf};

const MARK_BEGIN: &str = "-- BEGIN KwmSwitcher (managed)";
const MARK_END: &str = "-- END KwmSwitcher (managed)";
const SUPERVISE_ARG: &str = "--supervise";
/// Marks a launch by the login autostart entries. A duplicate of one of those
/// exits silently; only a launch the user asked for (launcher, terminal)
/// forwards "show the main window" to the running instance.
pub const AUTOSTART_ARG: &str = "--autostart";
const DESKTOP_NAME: &str = "KwmSwitcher";

fn desktop_file_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("autostart")
        .join(format!("{DESKTOP_NAME}.desktop"))
}

/// Arguments every autostart entry passes to the binary.
fn autostart_args() -> String {
    format!("{SUPERVISE_ARG} {AUTOSTART_ARG}")
}

/// Quotes a path for a Desktop Entry `Exec=` value: double quotes around the
/// argument, with the spec's reserved characters escaped, and `%` doubled so
/// it is not read as a field code.
fn desktop_exec_quote(path: &str) -> String {
    let mut quoted = String::with_capacity(path.len() + 2);
    quoted.push('"');
    for ch in path.chars() {
        match ch {
            '"' | '\\' | '$' | '`' => {
                quoted.push('\\');
                quoted.push(ch);
            }
            '%' => quoted.push_str("%%"),
            _ => quoted.push(ch),
        }
    }
    quoted.push('"');
    quoted
}

fn desktop_exec_line(exec_path: &str) -> String {
    format!(
        "Exec={} {}",
        desktop_exec_quote(exec_path),
        autostart_args()
    )
}

fn desktop_file_content(exec_path: &str) -> String {
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=KWM Switcher\n\
         {}\n\
         Icon=kwmswitcher\n\
         Comment=USB KVM switcher for monitor input\n\
         Hidden=false\n\
         NoDisplay=false\n\
         X-GNOME-Autostart-enabled=true\n",
        desktop_exec_line(exec_path)
    )
}

/// `~/.config/hypr/autostart.lua` when running on Omarchy.
fn omarchy_autostart_lua() -> Option<PathBuf> {
    let omarchy_path = std::env::var_os("OMARCHY_PATH")?;
    if omarchy_path.is_empty() {
        return None;
    }
    Some(dirs::config_dir()?.join("hypr").join("autostart.lua"))
}

/// Single-quotes a value for a POSIX shell when it needs it.
fn shell_quote(value: &str) -> String {
    let plain = !value.is_empty()
        && value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || "-_./=:@+,%".contains(ch));
    if plain {
        return value.to_string();
    }
    let mut quoted = String::with_capacity(value.len() + 2);
    quoted.push('\'');
    for ch in value.chars() {
        if ch == '\'' {
            quoted.push_str("'\\''");
        } else {
            quoted.push(ch);
        }
    }
    quoted.push('\'');
    quoted
}

/// Escapes a value as a Lua double-quoted string literal.
fn lua_quote(value: &str) -> String {
    let mut quoted = String::with_capacity(value.len() + 2);
    quoted.push('"');
    for ch in value.chars() {
        match ch {
            '\\' | '"' => {
                quoted.push('\\');
                quoted.push(ch);
            }
            '\n' => quoted.push_str("\\n"),
            '\r' => quoted.push_str("\\r"),
            _ => quoted.push(ch),
        }
    }
    quoted.push('"');
    quoted
}

fn hypr_autostart_block(exec_path: &str) -> String {
    let command = format!("{} {}", shell_quote(exec_path), autostart_args());
    format!(
        "{MARK_BEGIN}\no.launch_on_start({})\n{MARK_END}\n",
        lua_quote(&command)
    )
}

/// The unit `systemd-xdg-autostart-generator` derives from our entry.
fn our_autostart_unit() -> String {
    format!("app-{DESKTOP_NAME}@autostart.service")
}

/// Whether a generated unit name is an XDG autostart unit at all (any app).
fn is_autostart_unit(entry: &str) -> bool {
    entry.starts_with("app-") && entry.ends_with("@autostart.service")
}

/// Whether the session's systemd user manager already turns our `.desktop`
/// entry into a unit, in which case a Hyprland autostart line would only add a
/// duplicate.
///
/// The generator writes `app-<desktop file stem>@autostart.service` into the
/// runtime generator dir (a "late" generator; older systemd used the early
/// one, so check both). Our own unit is the direct proof; any other autostart
/// unit proves the generator runs here, which covers the case where the user
/// just enabled autostart and ours has not been regenerated yet.
fn xdg_autostart_is_managed() -> bool {
    let Some(runtime) = dirs::runtime_dir() else {
        return false;
    };
    let ours = our_autostart_unit();
    ["generator.late", "generator.early"].iter().any(|dir| {
        let dir = runtime.join("systemd").join(dir);
        if dir.join(&ours).exists() {
            return true;
        }
        std::fs::read_dir(&dir).is_ok_and(|entries| {
            entries
                .filter_map(Result::ok)
                .any(|entry| is_autostart_unit(&entry.file_name().to_string_lossy()))
        })
    })
}

/// The Hyprland block is the fallback for sessions whose XDG autostart is
/// never consumed. When systemd already owns the `.desktop` entry, adding it
/// starts the app a second time at login.
fn omarchy_block_needed() -> bool {
    omarchy_autostart_lua().is_some() && !xdg_autostart_is_managed()
}

/// Adds or removes the managed block, leaving all other lines untouched.
fn apply_block(content: &str, enable: bool, exec_path: &str) -> String {
    let mut out = String::with_capacity(content.len());
    let mut in_block = false;
    for line in content.lines() {
        match line.trim() {
            MARK_BEGIN => in_block = true,
            MARK_END => in_block = false,
            _ if !in_block => {
                out.push_str(line);
                out.push('\n');
            }
            _ => {}
        }
    }
    if enable {
        out.push_str(&hypr_autostart_block(exec_path));
    }
    out
}

fn write_file(path: &Path, content: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, content)
}

/// Adds or removes the managed block in the Omarchy autostart file.
fn update_omarchy_block(enabled: bool) -> std::io::Result<()> {
    let Some(path) = omarchy_autostart_lua() else {
        return Ok(());
    };
    // Distinguish "missing" (start from empty) from "unreadable" (leave it
    // alone): treating an unreadable file as empty would replace the user's
    // whole autostart file with just our block.
    let content = match std::fs::read_to_string(&path) {
        Ok(content) => content,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(err),
    };
    let updated = apply_block(&content, enabled, &current_exe_path());
    if updated == content {
        return Ok(());
    }
    write_file(&path, &updated)
}

fn omarchy_block_present() -> bool {
    omarchy_autostart_lua()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .is_some_and(|content| content.contains(MARK_BEGIN))
}

/// Applies the right autostart combination for this session: the `.desktop`
/// entry always, the Hyprland block only where XDG autostart is not consumed.
/// `enabled` is the user's wish.
fn apply_autostart(enabled: bool) -> std::io::Result<()> {
    let desktop = desktop_file_path();
    if enabled {
        write_file(&desktop, &desktop_file_content(&current_exe_path()))?;
    } else {
        match std::fs::remove_file(&desktop) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
    }
    update_omarchy_block(enabled && omarchy_block_needed())
}

/// True when an entry exists but its Exec line no longer matches the running
/// binary (e.g. after the checkout or home directory moved).
fn entry_is_stale() -> bool {
    let Ok(content) = std::fs::read_to_string(desktop_file_path()) else {
        return false;
    };
    let expected = desktop_exec_line(&current_exe_path());
    !content.lines().any(|line| line.trim() == expected)
}

/// Canonical path of the running executable (for the `Exec=` line). The
/// checkout lives behind a symlinked Developments dir on this machine, so
/// resolve the prefix — otherwise entries flip-flop between path spellings.
pub fn current_exe_path() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|path| std::fs::canonicalize(path).ok())
        .and_then(|path| path.to_str().map(str::to_string))
        .unwrap_or_else(|| "kwmswitcher".to_string())
}

pub fn is_enabled() -> bool {
    desktop_file_path().exists() || omarchy_block_present()
}

/// Writes the autostart entry (and the Omarchy block) and reports the first
/// I/O failure instead of only logging it, so the settings window can show it.
pub fn enable() -> std::io::Result<()> {
    apply_autostart(true)
}

pub fn disable() -> std::io::Result<()> {
    apply_autostart(false)
}

pub fn set_enabled(enabled: bool) -> std::io::Result<()> {
    if enabled {
        enable()
    } else {
        disable()
    }
}

/// Applies the cached flag at startup, rewriting entries that are missing,
/// stale, or predate the Omarchy mechanism.
///
/// `enable()` also drops a Hyprland block that has become redundant because
/// systemd now consumes the `.desktop` entry itself, which is how a session
/// that switched from a plain Hyprland start to systemd/uwsm stops launching
/// the app twice.
pub fn reconcile(config: &crate::config::AppConfig) {
    if !config.auto_start {
        return;
    }
    let omarchy_entry_missing = omarchy_block_needed() && !omarchy_block_present();
    let redundant_block = omarchy_block_present() && !omarchy_block_needed();
    if !is_enabled() || entry_is_stale() || omarchy_entry_missing || redundant_block {
        if let Err(err) = enable() {
            log::error!("Failed to reconcile autostart: {err}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_exec_quotes_and_escapes() {
        assert_eq!(
            desktop_exec_quote("/usr/bin/kwmswitcher"),
            "\"/usr/bin/kwmswitcher\""
        );
        assert_eq!(
            desktop_exec_quote("/home/me/My Apps/kwmswitcher"),
            "\"/home/me/My Apps/kwmswitcher\""
        );
        // `%` is a field code in Exec values and must be doubled.
        assert_eq!(desktop_exec_quote("/tmp/100%/app"), "\"/tmp/100%%/app\"");
        assert_eq!(desktop_exec_quote("/tmp/a\"b"), "\"/tmp/a\\\"b\"");
    }

    #[test]
    fn desktop_entry_uses_the_escaped_exec_line() {
        let content = desktop_file_content("/home/me/My Apps/kwmswitcher");
        assert!(content.contains("Exec=\"/home/me/My Apps/kwmswitcher\" --supervise --autostart"));
        // Icon names are case-sensitive on Linux and `install_icon` writes
        // `kwmswitcher.png`.
        assert!(content.contains("Icon=kwmswitcher"));
        assert!(content.starts_with("[Desktop Entry]\n"));
    }

    #[test]
    fn shell_quote_covers_spaces_and_quotes() {
        assert_eq!(shell_quote("/usr/bin/app"), "/usr/bin/app");
        assert_eq!(
            shell_quote("/home/me/My Apps/app"),
            "'/home/me/My Apps/app'"
        );
        assert_eq!(shell_quote("/tmp/it's"), "'/tmp/it'\\''s'");
    }

    #[test]
    fn lua_block_quotes_the_command() {
        let block = hypr_autostart_block("/home/me/My Apps/kwmswitcher");
        assert!(block.starts_with(MARK_BEGIN));
        assert!(block.ends_with(&format!("{MARK_END}\n")));
        assert!(block.contains(
            "o.launch_on_start(\"'/home/me/My Apps/kwmswitcher' --supervise --autostart\")"
        ));
    }

    #[test]
    fn apply_block_adds_removes_and_keeps_other_lines() {
        let original = "-- header\no.launch_on_start(\"other\")\n";
        let added = apply_block(original, true, "/usr/bin/kwmswitcher");
        assert!(added.contains("o.launch_on_start(\"other\")"));
        assert!(added.contains(MARK_BEGIN));
        assert!(
            added.contains("o.launch_on_start(\"/usr/bin/kwmswitcher --supervise --autostart\")")
        );

        let removed = apply_block(&added, false, "/usr/bin/kwmswitcher");
        assert!(!removed.contains(MARK_BEGIN));
        assert!(!removed.contains(MARK_END));
        assert!(removed.contains("o.launch_on_start(\"other\")"));

        // Idempotent: enabling twice keeps one block.
        let added_twice = apply_block(&added, true, "/usr/bin/kwmswitcher");
        assert_eq!(added_twice.matches(MARK_BEGIN).count(), 1);
        assert_eq!(added, added_twice);
    }

    #[test]
    fn omarchy_block_is_dropped_when_systemd_owns_the_desktop_entry() {
        // The login bug: both mechanisms ran, the second copy lost the
        // instance lock and opened the window. `reconcile` must rewrite the
        // file so only the block-free version is left.
        let with_block = apply_block(
            "-- header\no.launch_on_start(\"other\")\n",
            true,
            "/usr/bin/kwmswitcher",
        );
        let without = apply_block(&with_block, false, "/usr/bin/kwmswitcher");
        assert!(!without.contains(MARK_BEGIN));
        assert!(without.contains("o.launch_on_start(\"other\")"));
    }

    #[test]
    fn every_autostart_entry_is_tagged_as_autostart() {
        // The tag is what keeps a duplicate login launch from opening the
        // main window, so both mechanisms must carry it.
        assert!(autostart_args()
            .split_whitespace()
            .any(|a| a == AUTOSTART_ARG));
        assert!(desktop_file_content("/usr/bin/kwmswitcher").contains(AUTOSTART_ARG));
        assert!(hypr_autostart_block("/usr/bin/kwmswitcher").contains(AUTOSTART_ARG));
    }

    #[test]
    fn generated_unit_names_are_recognised() {
        // The generator derives its unit name from the .desktop stem; keep the
        // two spellings in step or the duplicate detection silently stops
        // matching.
        assert_eq!(
            our_autostart_unit(),
            format!("app-{DESKTOP_NAME}@autostart.service")
        );
        assert!(is_autostart_unit(&our_autostart_unit()));
        assert!(is_autostart_unit("app-warp-station@autostart.service"));
        assert!(!is_autostart_unit("app-Hyprland-kwmswitcher-1.scope"));
        assert!(!is_autostart_unit("xdg-desktop-autostart.target.wants"));
    }
}
