//! `launchd` and `systemd --user` service unit rendering, install, and removal.

use std::{
    collections::BTreeMap,
    ffi::OsString,
    fmt::Write as _,
    path::{Path, PathBuf},
};

use bok::Builder;
#[cfg(target_os = "macos")]
use unixd::service::render_launchd_plist as unixd_render_launchd_plist;
#[cfg(target_os = "linux")]
use unixd::service::render_systemd_units as unixd_render_systemd_units;
use unixd::service::{InstallOptions, ProcessType, Service, install, uninstall};

use crate::error::DaemonError;

/// Inputs describing a `soro` background service unit.
#[derive(Debug, Clone, Builder)]
pub struct ServiceSpec {
    /// Path to the `soro` executable.
    pub program: PathBuf,
    /// Extra CLI arguments passed after `program` (defaults to `["daemon",
    /// "start"]`).
    #[bok(default = default_daemon_args())]
    pub args: Vec<String>,
    /// Unix socket path listened on by the service manager.
    pub socket_path: PathBuf,
    /// Optional path for stdout logs (used by macOS `launchd`).
    pub stdout_log: Option<PathBuf>,
    /// Optional path for stderr logs (used by macOS `launchd`).
    pub stderr_log: Option<PathBuf>,
    /// Optional working directory for the service.
    pub working_dir: Option<PathBuf>,
    /// Explicit environment variables injected into the unit.
    #[bok(default)]
    pub env: BTreeMap<String, String>,
}

/// Rendered Linux `systemd --user` socket and service units.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemdUnits {
    /// `.socket` unit file contents.
    pub socket_unit: String,
    /// `.service` unit file contents.
    pub service_unit: String,
}

fn default_daemon_args() -> Vec<String> {
    vec!["daemon".to_owned(), "start".to_owned()]
}

/// Returns the canonical `unixd` service descriptor (`soro-v1`).
#[must_use]
pub fn soro_service() -> Service {
    Service::new("soro", crate::protocol())
}

/// Builds `unixd::service::InstallOptions` from a [`ServiceSpec`].
#[must_use]
pub fn install_options_from_spec(spec: &ServiceSpec) -> InstallOptions {
    let mut opts = InstallOptions::new()
        .with_process_type(ProcessType::Interactive)
        .envs(spec.env.iter().map(|(k, v)| (k.clone(), v.clone())));
    if let Some(stdout) = spec.stdout_log.as_ref() {
        opts = opts.with_stdout_log(stdout.clone());
    }
    if let Some(stderr) = spec.stderr_log.as_ref() {
        opts = opts.with_stderr_log(stderr.clone());
    }
    if let Some(dir) = spec.working_dir.as_ref() {
        opts = opts.with_working_dir(dir.clone());
    }
    opts
}

/// Installs the `soro` socket-activated background service via the host
/// service manager (`launchd` on macOS, `systemd --user` on Linux).
///
/// # Errors
///
/// Returns [`DaemonError::Service`] if rendering or activation fails.
pub fn install_service(spec: &ServiceSpec) -> Result<(), DaemonError> {
    let service = soro_service();
    let installed_path = service.socket_path().map_err(|err| DaemonError::Service {
        reason: err.to_string(),
    })?;
    if spec.socket_path != installed_path {
        return Err(DaemonError::Service {
            reason: format!(
                "unsupported socket path {}; expected {}",
                spec.socket_path.display(),
                installed_path.display()
            ),
        });
    }
    let args: Vec<OsString> = spec.args.iter().map(OsString::from).collect();
    let opts = install_options_from_spec(spec);
    install(&service, &spec.program, &args, &opts).map_err(|err| DaemonError::Service {
        reason: err.to_string(),
    })
}

/// Uninstalls the `soro` background service and removes its unit files.
///
/// # Errors
///
/// Returns [`DaemonError::Service`] if stopping or removing the service fails.
pub fn uninstall_service() -> Result<(), DaemonError> {
    let service = soro_service();
    uninstall(&service).map_err(|err| DaemonError::Service {
        reason: err.to_string(),
    })
}

/// Renders Linux `systemd --user` `.socket` and `.service` unit files with
/// `StartLimitBurst=100`, `TriggerLimitBurst=200`, `SocketMode=0600`, and
/// `DirectoryMode=0700`.
///
/// # Errors
///
/// Returns [`DaemonError::Service`] if any path or argument is invalid.
pub fn render_systemd_units(spec: &ServiceSpec) -> Result<SystemdUnits, DaemonError> {
    #[cfg(target_os = "linux")]
    {
        let service = soro_service();
        let args: Vec<OsString> = spec.args.iter().map(OsString::from).collect();
        let opts = install_options_from_spec(spec);
        let (socket_unit, service_unit) =
            unixd_render_systemd_units(&service, &spec.socket_path, &spec.program, &args, &opts)
                .map_err(|err| DaemonError::Service {
                    reason: err.to_string(),
                })?;
        Ok(SystemdUnits {
            socket_unit,
            service_unit,
        })
    }

    #[cfg(not(target_os = "linux"))]
    {
        render_systemd_units_portable(spec)
    }
}

/// Renders a macOS `launchd` `LaunchAgent` XML plist with socket activation,
/// `ProcessType=Interactive`, `EnablePressuredExit`, and explicit log paths.
///
/// # Errors
///
/// Returns [`DaemonError::Service`] if any path or argument is invalid.
pub fn render_launchd_plist(spec: &ServiceSpec) -> Result<String, DaemonError> {
    #[cfg(target_os = "macos")]
    {
        let service = soro_service();
        let args: Vec<OsString> = spec.args.iter().map(OsString::from).collect();
        let opts = install_options_from_spec(spec);
        unixd_render_launchd_plist(&service, &spec.socket_path, &spec.program, &args, &opts)
            .map_err(|err| DaemonError::Service {
                reason: err.to_string(),
            })
    }

    #[cfg(not(target_os = "macos"))]
    {
        render_launchd_plist_portable(spec)
    }
}

#[cfg(not(target_os = "linux"))]
fn render_systemd_units_portable(spec: &ServiceSpec) -> Result<SystemdUnits, DaemonError> {
    let label = soro_service().label();
    let socket = check_systemd_directive("ListenStream", path_utf8(&spec.socket_path)?)?;
    let program = path_utf8(&spec.program)?;

    let mut exec = quote_systemd_arg(program)?;
    for arg in &spec.args {
        exec.push(' ');
        exec.push_str(&quote_systemd_arg(arg)?);
    }

    let mut socket_unit = String::new();
    for line in [
        "[Unit]",
        &format!("Description={label} (Listener) socket"),
        "",
        "[Socket]",
        &format!("ListenStream={socket}"),
        "FileDescriptorName=Listener",
        "SocketMode=0600",
        "DirectoryMode=0700",
        "Accept=no",
        "TriggerLimitIntervalSec=2",
        "TriggerLimitBurst=200",
        "",
        "[Install]",
        "WantedBy=sockets.target",
    ] {
        let _ = writeln!(socket_unit, "{line}");
    }

    let mut service_unit = String::new();
    for line in [
        "[Unit]",
        &format!("Description={label}"),
        &format!("Requires={label}.socket"),
        &format!("After={label}.socket"),
        "StartLimitIntervalSec=10",
        "StartLimitBurst=100",
        "",
        "[Service]",
        &format!("ExecStart={exec}"),
        "StandardOutput=journal",
        "StandardError=journal",
    ] {
        let _ = writeln!(service_unit, "{line}");
    }
    if let Some(dir) = spec.working_dir.as_deref() {
        let safe_dir = check_systemd_directive("WorkingDirectory", path_utf8(dir)?)?;
        let _ = writeln!(service_unit, "WorkingDirectory={safe_dir}");
    }
    for (key, val) in &spec.env {
        let quoted_env = quote_systemd_env(key, val)?;
        let _ = writeln!(service_unit, "Environment={quoted_env}");
    }

    Ok(SystemdUnits {
        socket_unit,
        service_unit,
    })
}

#[cfg(not(target_os = "linux"))]
fn check_systemd_directive<'a>(field: &str, text: &'a str) -> Result<&'a str, DaemonError> {
    if text.contains(['\n', '\r', '\0']) {
        return Err(DaemonError::Service {
            reason: format!("{field} must not contain control newlines or zero bytes"),
        });
    }
    Ok(text)
}

#[cfg(not(target_os = "linux"))]
fn quote_systemd_arg(value: &str) -> Result<String, DaemonError> {
    let clean = check_systemd_directive("ExecStart", value)?;
    let mut out = String::with_capacity(clean.len() + 2);
    out.push('"');
    for ch in clean.chars() {
        match ch {
            '\\' => out.push_str(r"\\"),
            '"' => out.push_str(r#"\""#),
            '%' => out.push_str("%%"),
            '$' => out.push_str("$$"),
            other => out.push(other),
        }
    }
    out.push('"');
    Ok(out)
}

#[cfg(not(target_os = "linux"))]
fn quote_systemd_env(key: &str, val: &str) -> Result<String, DaemonError> {
    if key.is_empty() || key.contains(['=', '\n', '\r', '\0']) {
        return Err(DaemonError::Service {
            reason: format!("invalid systemd environment key `{key}`"),
        });
    }
    let clean_val = check_systemd_directive("Environment", val)?;
    let mut out = String::with_capacity(key.len() + clean_val.len() + 3);
    out.push('"');
    out.push_str(key);
    out.push('=');
    for ch in clean_val.chars() {
        match ch {
            '\\' => out.push_str(r"\\"),
            '"' => out.push_str(r#"\""#),
            '%' => out.push_str("%%"),
            other => out.push(other),
        }
    }
    out.push('"');
    Ok(out)
}

#[cfg(not(target_os = "macos"))]
fn render_launchd_plist_portable(spec: &ServiceSpec) -> Result<String, DaemonError> {
    let label = soro_service().label();
    let socket = xml_escape(path_utf8(&spec.socket_path)?);
    let program = xml_escape(path_utf8(&spec.program)?);

    let mut out = String::new();
    for line in [
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">"#,
        r#"<plist version="1.0">"#,
        "<dict>",
        "\t<key>Label</key>",
        &format!("\t<string>{label}</string>"),
        "\t<key>ProgramArguments</key>",
        "\t<array>",
        &format!("\t\t<string>{program}</string>"),
    ] {
        let _ = writeln!(out, "{line}");
    }
    for arg in &spec.args {
        let _ = writeln!(out, "\t\t<string>{}</string>", xml_escape(arg));
    }
    for line in [
        "\t</array>",
        "\t<key>Sockets</key>",
        "\t<dict>",
        "\t\t<key>Listener</key>",
        "\t\t<dict>",
        "\t\t\t<key>SockFamily</key>",
        "\t\t\t<string>Unix</string>",
        "\t\t\t<key>SockPathName</key>",
        &format!("\t\t\t<string>{socket}</string>"),
        "\t\t\t<key>SockPathMode</key>",
        "\t\t\t<integer>384</integer>",
        "\t\t</dict>",
        "\t</dict>",
        "\t<key>ThrottleInterval</key>",
        "\t<integer>1</integer>",
        "\t<key>ProcessType</key>",
        "\t<string>Interactive</string>",
        "\t<key>EnablePressuredExit</key>",
        "\t<true/>",
        "\t<key>EnableTransactions</key>",
        "\t<true/>",
    ] {
        let _ = writeln!(out, "{line}");
    }
    if let Some(dir) = spec.working_dir.as_deref() {
        let _ = writeln!(out, "\t<key>WorkingDirectory</key>");
        let _ = writeln!(out, "\t<string>{}</string>", xml_escape(path_utf8(dir)?));
    }
    if let Some(stdout) = spec.stdout_log.as_deref() {
        let _ = writeln!(out, "\t<key>StandardOutPath</key>");
        let _ = writeln!(out, "\t<string>{}</string>", xml_escape(path_utf8(stdout)?));
    }
    if let Some(stderr) = spec.stderr_log.as_deref() {
        let _ = writeln!(out, "\t<key>StandardErrorPath</key>");
        let _ = writeln!(out, "\t<string>{}</string>", xml_escape(path_utf8(stderr)?));
    }
    if !spec.env.is_empty() {
        let _ = writeln!(out, "\t<key>EnvironmentVariables</key>");
        let _ = writeln!(out, "\t<dict>");
        for (key, val) in &spec.env {
            let _ = writeln!(out, "\t\t<key>{}</key>", xml_escape(key));
            let _ = writeln!(out, "\t\t<string>{}</string>", xml_escape(val));
        }
        let _ = writeln!(out, "\t</dict>");
    }
    let _ = writeln!(out, "</dict>");
    let _ = writeln!(out, "</plist>");
    Ok(out)
}

#[cfg(any(not(target_os = "linux"), not(target_os = "macos")))]
fn path_utf8(path: &Path) -> Result<&str, DaemonError> {
    path.to_str().ok_or_else(|| DaemonError::Service {
        reason: format!("non-utf8 path: {}", path.display()),
    })
}

#[cfg(not(target_os = "macos"))]
fn xml_escape(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}
