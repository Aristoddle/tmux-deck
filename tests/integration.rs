use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_tmux-deck"))
}

struct PrivateTmux {
    sock: String,
    tmp_dir: PathBuf,
}

impl PrivateTmux {
    fn new(tag: &str) -> Self {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let sock = format!("tdeck-test-{tag}-{pid}-{n}");
        let tmp_dir = PathBuf::from(format!("/tmp/tdeck-test-{tag}-{pid}-{n}"));
        let _ = fs::create_dir_all(&tmp_dir);
        let s = Self { sock, tmp_dir };
        let out = s.tmux(&["new-session", "-d", "-s", "base", "-c", "/tmp", "sleep 300"]);
        assert!(
            out.status.success(),
            "failed to start private tmux: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        s
    }

    fn tmux(&self, args: &[&str]) -> Output {
        Command::new("tmux")
            .args(["-L", &self.sock, "-f", "/dev/null"])
            .args(args)
            .env_remove("TMUX")
            .output()
            .expect("tmux binary must be installed for integration tests")
    }

    fn tmux_out(&self, args: &[&str]) -> String {
        let out = self.tmux(args);
        assert!(
            out.status.success(),
            "tmux {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn deck(&self, args: &[&str], reaper_bin: Option<&PathBuf>) -> Output {
        let mut cmd = Command::new(bin());
        cmd.args(args)
            .env("TMUX_DECK_SOCKET", &self.sock)
            .env_remove("TMUX_DECK_SOCKET_PATH")
            .env_remove("TMUX_FLEET_SOCKET")
            .env_remove("TMUX_FLEET_SOCKET_PATH")
            .env_remove("TMUX");
        if let Some(reaper) = reaper_bin {
            cmd.env("FLEET_GHOST_REAPER_BIN", reaper);
        }
        cmd.output().expect("failed to run tmux-deck")
    }
}

impl Drop for PrivateTmux {
    fn drop(&mut self) {
        let _ = self.tmux(&["kill-server"]);
        let _ = fs::remove_dir_all(&self.tmp_dir);
    }
}

#[test]
fn cli_version_help_and_self_test() {
    for flag in ["--version", "--help", "--self-test"] {
        let out = Command::new(bin()).arg(flag).output().unwrap();
        assert!(out.status.success(), "{flag} failed");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(!stdout.trim().is_empty(), "{flag} printed empty output");
    }
}

#[test]
fn doctor_reports_private_server_state() {
    let srv = PrivateTmux::new("doctor");
    let out = srv.deck(&["doctor"], None);
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains(&format!("socket: {}", srv.sock)),
        "expected socket line in:\n{stdout}"
    );
    assert!(stdout.contains("live:   1 non-grid session(s)"), "{stdout}");
}

#[test]
fn adopt_or_create_reuses_idle_unnamed_fleet_shell_and_skips_labeled() {
    let srv = PrivateTmux::new("adopt");

    // 1. Labeled blank fleet shell — MUST NOT be adopted.
    let labeled_sid = srv.tmux_out(&[
        "new-session",
        "-d",
        "-P",
        "-F",
        "#{session_id}",
        "-s",
        "fleet-6b311111-1111",
        "-c",
        "/tmp",
        "/bin/zsh",
        "-f",
    ]);
    srv.tmux_out(&[
        "set-option",
        "-q",
        "-t",
        &labeled_sid,
        "@fleet_managed",
        "1",
    ]);
    srv.tmux_out(&[
        "set-option",
        "-q",
        "-t",
        &labeled_sid,
        "@fleet_pristine",
        "1",
    ]);
    srv.tmux_out(&["set-option", "-q", "-t", &labeled_sid, "@shell_idle", "1"]);
    srv.tmux_out(&[
        "set-option",
        "-q",
        "-t",
        &labeled_sid,
        "@fleet_label",
        "keep-me",
    ]);

    // 2. Unlabeled idle fleet shell — SHOULD be adopted (Pass 2: managed + idle, no pristine).
    let idle_sid = srv.tmux_out(&[
        "new-session",
        "-d",
        "-P",
        "-F",
        "#{session_id}",
        "-s",
        "fleet-6b322222-2222",
        "-c",
        "/tmp",
        "/bin/zsh",
        "-f",
    ]);
    srv.tmux_out(&["set-option", "-q", "-t", &idle_sid, "@fleet_managed", "1"]);
    srv.tmux_out(&["set-option", "-q", "-t", &idle_sid, "@shell_idle", "1"]);
    std::thread::sleep(std::time::Duration::from_millis(150));

    let out = srv.deck(&["adopt-or-create", "--print-only"], None);
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let line = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let picked = line.split('\t').next().unwrap_or("");
    assert_eq!(
        picked, idle_sid,
        "should adopt unlabeled idle fleet shell (line={line:?})"
    );

    // Pass 1 must stamp @fleet_claiming so a concurrent tab cannot double-adopt it.
    let claim = srv.tmux_out(&["show-option", "-qv", "-t", &idle_sid, "@fleet_claiming"]);
    assert!(
        !claim.is_empty(),
        "Pass 1 adoption must stamp @fleet_claiming"
    );

    // Second immediate adopt-or-create must skip both the claimed session and the labeled one.
    let out2 = srv.deck(&["adopt-or-create", "--print-only"], None);
    assert!(out2.status.success());
    let line2 = String::from_utf8_lossy(&out2.stdout).trim().to_string();
    let picked2 = line2.split('\t').next().unwrap_or("");
    assert_ne!(picked2, idle_sid);
    assert_ne!(picked2, labeled_sid);
}

#[test]
fn popout_mirror_and_dock_roundtrip() {
    let srv = PrivateTmux::new("popdock");

    let left_pane = srv.tmux_out(&["list-panes", "-t", "base", "-F", "#{pane_id}"]);
    let right_pane = srv.tmux_out(&[
        "split-window",
        "-h",
        "-t",
        "base",
        "-P",
        "-F",
        "#{pane_id}",
        "sleep 300",
    ]);
    assert_ne!(left_pane, right_pane);

    let out = srv.deck(
        &["popout", "--pane", &right_pane, "--mirror", "--print-only"],
        None,
    );
    assert!(
        out.status.success(),
        "popout failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let line = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let solo_sid = line.split('\t').next().unwrap_or("").to_string();
    assert!(solo_sid.starts_with('$'), "unexpected solo sid: {line}");

    // Base session should still have 2 panes (left + live mirror).
    let base_panes = srv.tmux_out(&["list-panes", "-t", "base", "-F", "#{pane_id}"]);
    assert_eq!(
        base_panes.lines().count(),
        2,
        "mirror should remain in base"
    );

    let solo_pane = srv.tmux_out(&["list-panes", "-t", &solo_sid, "-F", "#{pane_id}"]);
    let home_sid = srv.tmux_out(&[
        "display-message",
        "-p",
        "-t",
        &solo_pane,
        "#{@dock_home_session}",
    ]);
    assert!(home_sid.starts_with('$'), "home_sid={home_sid}");

    let dock_out = srv.deck(&["dock", "--pane", &solo_pane], None);
    assert!(
        dock_out.status.success(),
        "dock failed: {}",
        String::from_utf8_lossy(&dock_out.stderr)
    );

    let after_panes = srv.tmux_out(&["list-panes", "-t", "base", "-F", "#{pane_id}"]);
    assert_eq!(after_panes.lines().count(), 2);
    let cleared = srv.tmux_out(&[
        "display-message",
        "-p",
        "-t",
        &solo_pane,
        "#{@dock_home_session}",
    ]);
    assert!(
        cleared.is_empty(),
        "dock must unset @dock_home_session, got: {cleared}"
    );
}

#[test]
fn grid_builds_live_monitor_tiles() {
    let srv = PrivateTmux::new("grid");
    let s1 = srv.tmux_out(&[
        "new-session",
        "-d",
        "-P",
        "-F",
        "#{session_id}",
        "-s",
        "worker-a",
        "sleep 300",
    ]);
    let s2 = srv.tmux_out(&[
        "new-session",
        "-d",
        "-P",
        "-F",
        "#{session_id}",
        "-s",
        "worker-b",
        "sleep 300",
    ]);

    let out = srv.deck(
        &[
            "grid",
            "--sessions",
            &format!("{s1},{s2}"),
            "--label",
            "mon-2",
            "--print-only",
        ],
        None,
    );
    assert!(
        out.status.success(),
        "grid failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let gline = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let gsid = gline.split('\t').next().unwrap_or("").to_string();
    assert!(gsid.starts_with('$'), "gsid={gline}");

    let is_grid = srv.tmux_out(&["show-option", "-qv", "-t", &gsid, "@fleet_grid"]);
    assert_eq!(is_grid, "1");

    let mirrors = srv.tmux_out(&["list-panes", "-t", &gsid, "-F", "#{@mirror_target}"]);
    let mirror_list: Vec<&str> = mirrors.lines().collect();
    assert_eq!(mirror_list, vec![s1.as_str(), s2.as_str()]);
}

#[test]
fn reap_idle_prompt_binds_confirmed_only_session_ids() {
    let srv = PrivateTmux::new("reap");
    let stub_dir = srv.tmp_dir.join("bin");
    fs::create_dir_all(&stub_dir).unwrap();
    let log_file = srv.tmp_dir.join("reaper-args.log");
    let stub = stub_dir.join("fleet-ghost-reaper");

    let script = format!(
        r#"#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$*" >> "{log}"
for a in "$@"; do
  if [[ "$a" == "--apply" ]]; then
    echo '{{"reaped": 1}}'
    exit 0
  fi
done
cat <<'JSON'
{{
  "plan": [
    {{"session_id": "$7", "session": "fleet-6b399999-aaaa", "verdict": "reap", "reasons": ["idle 60s"]}},
    {{"session_id": "$8", "session": "fleet-6b399999-bbbb", "verdict": "keep", "reasons": ["named seat (--unnamed-only)"]}}
  ]
}}
JSON
exit 0
"#,
        log = log_file.display()
    );
    fs::write(&stub, script).unwrap();
    fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).unwrap();

    let out = srv.deck(
        &["reap-idle-prompt", "--min-idle", "60", "--yes"],
        Some(&stub),
    );
    assert!(
        out.status.success(),
        "reap-idle-prompt failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let log = fs::read_to_string(&log_file).unwrap();
    let lines: Vec<&str> = log.lines().collect();
    assert_eq!(lines.len(), 2, "expected dry-run + apply calls, got: {log}");
    assert!(lines[0].contains("--json"));
    assert!(!lines[0].contains("--apply"));
    assert!(lines[0].contains("--unnamed-only"));
    assert!(lines[0].contains("--keep-last-on-named-server"));
    assert!(
        lines[1].contains("--apply") && lines[1].contains("--only-session $7=fleet-6b399999-aaaa"),
        "apply call must bind exact confirmed session id=name: {}",
        lines[1]
    );
    assert!(
        !lines[1].contains("$8"),
        "skipped named session must not be passed to --only-session"
    );
}
