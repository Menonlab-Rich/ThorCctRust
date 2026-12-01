//! Client for the `ThorCctHost` sidecar process, which hosts the managed CCT
//! SDK and speaks JSON lines on stdin/stdout.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::thread;
use std::time::Duration;

use serde_json::{json, Value};

use crate::SdkError;

/// How to launch the managed host.
pub enum HostCommand {
    /// Self-contained published executable.
    Executable(PathBuf),
    /// Framework-dependent DLL launched through a .NET muxer.
    DotNet { dotnet: PathBuf, dll: PathBuf },
}

impl HostCommand {
    fn command(&self) -> Command {
        match self {
            Self::Executable(exe) => Command::new(exe),
            Self::DotNet { dotnet, dll } => {
                let mut cmd = Command::new(dotnet);
                cmd.arg(dll);
                cmd
            }
        }
    }
}

/// Running host daemon session.
pub(crate) struct Daemon {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: i64,
}

impl Daemon {
    /// Spawn the host daemon and run the SDK init handshake.
    pub fn spawn(
        host: &HostCommand,
        log_level: i32,
        with_virtual: bool,
    ) -> Result<Self, SdkError> {
        let mut child = host
            .command()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| SdkError::Host(format!("spawning host daemon: {e}")))?;

        // SDK log output goes to stderr; forward it to our stderr.
        if let Some(stderr) = child.stderr.take() {
            thread::spawn(move || {
                let reader = BufReader::new(stderr);
                for line in reader.lines() {
                    match line {
                        Ok(text) => eprintln!("[sdk] {text}"),
                        Err(_) => break,
                    }
                }
            });
        }

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| SdkError::Host("daemon stdin unavailable".into()))?;
        let stdout = BufReader::new(
            child
                .stdout
                .take()
                .ok_or_else(|| SdkError::Host("daemon stdout unavailable".into()))?,
        );

        let mut daemon = Self {
            child,
            stdin,
            stdout,
            next_id: 1,
        };
        daemon.request("init", json!({ "logLevel": log_level, "virtual": with_virtual }))?;
        Ok(daemon)
    }

    /// Send a command and return the full response object.
    pub fn request(&mut self, cmd: &str, args: Value) -> Result<Value, SdkError> {
        let id = self.next_id;
        self.next_id += 1;

        let mut request = json!({ "id": id, "cmd": cmd });
        if let Value::Object(map) = args {
            let request_obj = request.as_object_mut().expect("request is an object");
            for (k, v) in map {
                request_obj.insert(k, v);
            }
        }
        let mut line = serde_json::to_string(&request)
            .map_err(|e| SdkError::Host(format!("serializing request: {e}")))?;
        line.push('\n');
        self.stdin
            .write_all(line.as_bytes())
            .and_then(|()| self.stdin.flush())
            .map_err(|e| {
                SdkError::Host(format!(
                    "writing to host daemon (did it exit?): {e}"
                ))
            })?;

        let mut response = String::new();
        let bytes = self
            .stdout
            .read_line(&mut response)
            .map_err(|e| SdkError::Host(format!("reading from host daemon: {e}")))?;
        if bytes == 0 {
            return Err(SdkError::Host(
                "host daemon terminated unexpectedly".into(),
            ));
        }

        let value: Value = serde_json::from_str(&response)
            .map_err(|e| SdkError::Host(format!("parsing host response: {e}: {response}")))?;
        match value.get("id").and_then(Value::as_i64) {
            Some(v) if v == id => {}
            _ => {
                return Err(SdkError::Host(format!(
                    "unexpected host response id: {response}"
                )))
            }
        }
        if value.get("ok").and_then(Value::as_bool) != Some(true) {
            let message = value
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("unknown error")
                .to_string();
            return Err(SdkError::Command { message });
        }
        Ok(value)
    }

    /// Graceful shutdown: dispose SDK state, ask the daemon to exit, wait.
    pub fn shutdown(&mut self) {
        let _ = self.request("dispose", json!({}));
        let _ = self.request("exit", json!({}));
        let _ = self.child.wait();
    }

    /// Best-effort termination.
    fn terminate(&mut self) {
        if self.child.try_wait().map(|s| s.is_some()).unwrap_or(true) {
            return;
        }
        let _ = self
            .stdin
            .write_all(b"{\"id\":0,\"cmd\":\"exit\"}\n")
            .and_then(|()| self.stdin.flush());
        for _ in 0..40 {
            if self
                .child
                .try_wait()
                .map(|s| s.is_some())
                .unwrap_or(true)
            {
                return;
            }
            thread::sleep(Duration::from_millis(25));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        self.terminate();
    }
}

/// Locate the managed host: explicit path, `THORCCT_HOST` env, a
/// self-contained publish directory relative to this executable or the
/// current directory, or (as a fallback) a framework-dependent build plus a
/// .NET muxer.
pub fn locate_host(
    explicit: Option<&Path>,
    dotnet_explicit: Option<&Path>,
) -> Result<HostCommand, String> {
    if let Some(p) = explicit {
        return resolve_explicit(p, dotnet_explicit);
    }
    if let Ok(env_path) = std::env::var("THORCCT_HOST") {
        return resolve_explicit(Path::new(&env_path), dotnet_explicit);
    }

    let exe_name = if cfg!(windows) {
        "ThorCctHost.exe"
    } else {
        "ThorCctHost"
    };

    let mut self_contained: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            for publish in publish_dirs(&dir.join("..")) {
                self_contained.push(publish.join(exe_name));
            }
            self_contained.push(dir.join(exe_name));
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        for publish in publish_dirs(&cwd) {
            self_contained.push(publish.join(exe_name));
        }
    }

    for candidate in &self_contained {
        if candidate.is_file() {
            return Ok(HostCommand::Executable(candidate.clone()));
        }
    }

    // Framework-dependent fallback: ThorCctHost.dll plus a .NET muxer.
    let mut dlls: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            for cfg in ["Release", "Debug"] {
                dlls.push(
                    dir.join("..")
                        .join("ThorCctHost")
                        .join("bin")
                        .join(cfg)
                        .join("net8.0")
                        .join("ThorCctHost.dll"),
                );
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        for cfg in ["Release", "Debug"] {
            dlls.push(
                cwd.join("ThorCctHost")
                    .join("bin")
                    .join(cfg)
                    .join("net8.0")
                    .join("ThorCctHost.dll"),
            );
        }
    }
    for dll in &dlls {
        if dll.is_file() {
            let dotnet = locate_dotnet(dotnet_explicit)?;
            return Ok(HostCommand::DotNet {
                dotnet,
                dll: dll.clone(),
            });
        }
    }

    Err(format!(
        "cannot locate the ThorCctHost daemon; publish it with:\n  \
         dotnet publish ThorCctHost/ThorCctHost.csproj -c Release -r {target}-linux --self-contained\n\
         or pass --host / THORCCT_HOST",
        target = std::env::consts::ARCH,
    ))
}

/// Find `ThorCctHost/bin/<config>/<tfm>/<rid>/publish` directories under
/// `base`, Release configs first.
fn publish_dirs(base: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(bin) = std::fs::read_dir(base.join("ThorCctHost").join("bin")) else {
        return out;
    };
    let mut found = Vec::new();
    for config in bin.flatten() {
        let Ok(tfm_dir) = std::fs::read_dir(config.path()) else {
            continue;
        };
        for tfm in tfm_dir.flatten() {
            let Ok(rid_dir) = std::fs::read_dir(tfm.path()) else {
                continue;
            };
            for rid in rid_dir.flatten() {
                let publish = rid.path().join("publish");
                if publish.is_dir() {
                    found.push(publish);
                }
            }
        }
    }
    found.sort_by_key(|p| {
        let s = p.to_string_lossy();
        if s.contains("Debug") {
            1
        } else {
            0
        }
    });
    out.extend(found);
    out
}

fn resolve_explicit(p: &Path, dotnet_explicit: Option<&Path>) -> Result<HostCommand, String> {
    if p.extension().and_then(|e| e.to_str()) == Some("dll") {
        return Ok(HostCommand::DotNet {
            dotnet: locate_dotnet(dotnet_explicit)?,
            dll: p.to_path_buf(),
        });
    }
    if p.is_file() {
        return Ok(HostCommand::Executable(p.to_path_buf()));
    }
    Err(format!("host daemon {} does not exist", p.display()))
}

/// Find a `dotnet` muxer able to run framework-dependent builds.
pub fn locate_dotnet(explicit: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(p) = explicit {
        if p.is_file() {
            return Ok(p.to_path_buf());
        }
        return Err(format!("dotnet {} does not exist", p.display()));
    }
    if let Ok(env_path) = std::env::var("THORCCT_DOTNET") {
        let p = PathBuf::from(env_path);
        if p.is_file() {
            return Ok(p);
        }
    }
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(if cfg!(windows) { "dotnet.exe" } else { "dotnet" });
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            roots.push(dir.join("..").join(".dotnet8"));
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        roots.push(cwd.join(".dotnet8"));
    }
    #[cfg(unix)]
    {
        roots.push(PathBuf::from("/usr/share/dotnet"));
        roots.push(PathBuf::from("/usr/lib/dotnet"));
        if let Ok(home) = std::env::var("HOME") {
            roots.push(Path::new(&home).join(".dotnet"));
        }
    }
    for root in &roots {
        let candidate = root.join(if cfg!(windows) { "dotnet.exe" } else { "dotnet" });
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    Err("cannot find a `dotnet` muxer (set --dotnet / THORCCT_DOTNET)".into())
}
