use std::env;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// Portable tmux IPC wrapper supporting private `-L` / `-S` sockets and `$TMUX` inheritance.
#[derive(Clone, Debug)]
pub struct TmuxClient {
    pub bin: PathBuf,
    pub socket_path: Option<String>,
    pub socket_name: Option<String>,
}

impl TmuxClient {
    pub fn from_env() -> Result<Self, String> {
        let bin = resolve_tmux()?;
        let socket_path = non_empty_env("TMUX_DECK_SOCKET_PATH")
            .or_else(|| non_empty_env("TMUX_FLEET_SOCKET_PATH"));
        let socket_name = if socket_path.is_some() {
            None
        } else {
            non_empty_env("TMUX_DECK_SOCKET").or_else(|| non_empty_env("TMUX_FLEET_SOCKET"))
        };
        Ok(Self {
            bin,
            socket_path,
            socket_name,
        })
    }

    /// Socket path to forward into nested `_watch` processes (which unset `$TMUX`).
    pub fn effective_socket_path(&self) -> Option<String> {
        if let Some(p) = &self.socket_path {
            return Some(p.clone());
        }
        if self.socket_name.is_some() {
            return None;
        }
        env::var("TMUX")
            .ok()
            .and_then(|v| v.split(',').next().map(str::to_string))
            .filter(|s| !s.is_empty())
    }

    pub fn base_command(&self) -> Command {
        let mut cmd = Command::new(&self.bin);
        if let Some(p) = &self.socket_path {
            cmd.args(["-S", p]);
        } else if let Some(s) = &self.socket_name {
            cmd.args(["-L", s]);
        }
        cmd
    }

    pub fn run(&self, args: &[&str]) -> Result<Output, String> {
        self.base_command()
            .args(args)
            .output()
            .map_err(|e| format!("failed to execute {}: {e}", self.bin.display()))
    }

    pub fn run_owned(&self, args: &[String]) -> Result<Output, String> {
        self.base_command()
            .args(args)
            .output()
            .map_err(|e| format!("failed to execute {}: {e}", self.bin.display()))
    }

    /// Execute multiple tmux subcommands in one process/IPC round-trip separated by `;`.
    pub fn chain(&self, cmds: &[Vec<String>]) -> Result<Output, String> {
        let mut argv: Vec<String> = Vec::new();
        for sub in cmds {
            if sub.is_empty() {
                continue;
            }
            if !argv.is_empty() {
                argv.push(";".to_string());
            }
            argv.extend(sub.iter().cloned());
        }
        self.run_owned(&argv)
    }

    pub fn say(&self, msg: &str, client_tty: &str) {
        let safe = msg.replace('#', "##");
        let mut args: Vec<&str> = vec!["display-message"];
        if !client_tty.is_empty() {
            args.extend(["-c", client_tty]);
        }
        args.extend(["--", &safe]);
        let _ = self.run(&args);
    }

    pub fn switch_client(&self, target: &str, client_tty: &str) -> bool {
        let mut args: Vec<&str> = vec!["switch-client"];
        if !client_tty.is_empty() {
            args.extend(["-c", client_tty]);
        }
        args.extend(["-t", target]);
        self.run(&args).map(|o| o.status.success()).unwrap_or(false)
    }

    pub fn resolve_pane_and_client(&self, pane: &str, client_tty: &str) -> (String, String) {
        let mut p = pane.to_string();
        let mut c = client_tty.to_string();
        if !p.is_empty() && !c.is_empty() {
            return (p, c);
        }
        if let Ok(out) = self.run(&["display-message", "-p", "#{pane_id}\t#{client_tty}"]) {
            if out.status.success() {
                let s = String::from_utf8_lossy(&out.stdout);
                let trimmed = s.trim_end_matches(&['\r', '\n'][..]);
                if let Some((rp, rc)) = trimmed.split_once('\t') {
                    if p.is_empty() && is_pane_id(rp) {
                        p = rp.to_string();
                    }
                    if c.is_empty() && !rc.is_empty() {
                        c = rc.to_string();
                    }
                }
            }
        }
        (p, c)
    }
}

pub fn non_empty_env(name: &str) -> Option<String> {
    env::var(name).ok().filter(|v| !v.is_empty())
}

pub fn is_executable(path: &Path) -> bool {
    fs::metadata(path)
        .map(|m| m.is_file() && (m.permissions().mode() & 0o111 != 0))
        .unwrap_or(false)
}

pub fn find_in_path(name: &str) -> Option<PathBuf> {
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        let cand = dir.join(name);
        if is_executable(&cand) {
            return Some(cand);
        }
    }
    None
}

pub fn resolve_tmux() -> Result<PathBuf, String> {
    if let Some(p) = non_empty_env("TMUX_BIN") {
        let pb = PathBuf::from(&p);
        if is_executable(&pb) {
            return Ok(pb);
        }
    }
    for cand in [
        "/opt/homebrew/bin/tmux",
        "/usr/local/bin/tmux",
        "/usr/bin/tmux",
    ] {
        let pb = PathBuf::from(cand);
        if is_executable(&pb) {
            return Ok(pb);
        }
    }
    find_in_path("tmux").ok_or_else(|| "tmux binary not found".to_string())
}

pub fn resolve_fzf() -> Option<PathBuf> {
    if let Some(p) = non_empty_env("FZF_BIN") {
        let pb = PathBuf::from(p);
        if is_executable(&pb) {
            return Some(pb);
        }
    }
    if let Some(home) = non_empty_env("HOME") {
        let installs = Path::new(&home).join(".local/share/mise/installs/fzf");
        if let Ok(entries) = fs::read_dir(&installs) {
            let mut dirs: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
            dirs.sort();
            for d in dirs.into_iter().rev() {
                for rel in ["bin/fzf", "fzf"] {
                    let cand = d.join(rel);
                    if is_executable(&cand) {
                        return Some(cand);
                    }
                }
            }
        }
    }
    for cand in [
        "/opt/homebrew/bin/fzf",
        "/usr/local/bin/fzf",
        "/usr/bin/fzf",
    ] {
        let pb = PathBuf::from(cand);
        if is_executable(&pb) {
            return Some(pb);
        }
    }
    find_in_path("fzf")
}

pub fn resolve_reaper() -> Option<PathBuf> {
    if let Some(p) = non_empty_env("FLEET_GHOST_REAPER_BIN") {
        let pb = PathBuf::from(p);
        if is_executable(&pb) {
            return Some(pb);
        }
    }
    if let Ok(exe) = env::current_exe() {
        if let Some(dir) = exe.parent() {
            for name in ["fleet-ghost-reaper", "executable_fleet-ghost-reaper"] {
                let cand = dir.join(name);
                if is_executable(&cand) {
                    return Some(cand);
                }
            }
        }
    }
    find_in_path("fleet-ghost-reaper")
}

pub fn is_session_id(s: &str) -> bool {
    s.starts_with('$') && s.len() > 1 && s[1..].bytes().all(|b| b.is_ascii_digit())
}

pub fn is_pane_id(s: &str) -> bool {
    s.starts_with('%') && s.len() > 1 && s[1..].bytes().all(|b| b.is_ascii_digit())
}

pub fn is_generic_fleet_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("fleet-") else {
        return false;
    };
    let Some((a, b)) = rest.split_once('-') else {
        return false;
    };
    !a.is_empty()
        && !b.is_empty()
        && a.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
        && b.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}

pub fn sanitize_label(raw: &str, max_len: usize) -> String {
    raw.chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '/' | '-'))
        .take(max_len)
        .collect()
}

pub fn is_semver(s: &str) -> bool {
    let mut parts = s.split('.');
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(a), Some(b), Some(c), None) => {
            !a.is_empty()
                && !b.is_empty()
                && !c.is_empty()
                && a.bytes().all(|ch| ch.is_ascii_digit())
                && b.bytes().all(|ch| ch.is_ascii_digit())
                && c.bytes().all(|ch| ch.is_ascii_digit())
        }
        _ => false,
    }
}

pub fn is_login_shell(cmd: &str) -> bool {
    matches!(cmd, "zsh" | "bash" | "fish" | "sh" | "-zsh" | "-bash")
}

pub fn is_active_agent_state(st: &str) -> bool {
    matches!(st, "working" | "blocked" | "error")
}
